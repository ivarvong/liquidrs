//! Execution context for Liquid template rendering.
//!
//! Implements Ruby Liquid's three-layer variable resolution: local scopes (pushed
//! by `for`/`tablerow`, written by `assign`), environments (render-time assigns
//! from the caller), and static environments (inherited across `render` tag
//! boundaries). Also manages increment/decrement counters, cycle state,
//! `offset:continue` registers, partial caching, and render-depth limiting.

use crate::fastmap::{new_hash_map, new_index_map, HashMap, IndexMap};
use smallvec::{smallvec, SmallVec};
use std::sync::Arc;

use crate::error::LiquidError;
use crate::runtime::interrupts::Interrupt;
use crate::value::Value;

/// Maximum nesting depth for `render`/`include` tag recursion.
pub const MAX_DEPTH: usize = 99;

/// Trait for resolving partial template names to source strings.
/// The default implementation ([`MapFileSystem`]) uses an in-memory map.
pub trait FileSystem {
    fn read_template(&self, name: &str) -> Result<String, LiquidError>;
}

/// In-memory filesystem backed by a `HashMap<String, String>`.
/// Resolves partial names with optional `.liquid` extension handling.
pub struct MapFileSystem {
    templates: HashMap<String, String>,
}

impl MapFileSystem {
    /// Constructs a new in-memory filesystem from a map of template name to source.
    pub fn new(templates: HashMap<String, String>) -> Self {
        MapFileSystem { templates }
    }
}

impl FileSystem for MapFileSystem {
    fn read_template(&self, name: &str) -> Result<String, LiquidError> {
        if let Some(content) = self.templates.get(name) {
            return Ok(content.clone());
        }
        // Try with .liquid extension
        let with_ext = format!("{}.liquid", name);
        if let Some(content) = self.templates.get(&with_ext) {
            return Ok(content.clone());
        }
        // Try stripping .liquid extension (only if stripping produces a non-empty name)
        if let Some(stripped) = name.strip_suffix(".liquid") {
            if !stripped.is_empty() {
                if let Some(content) = self.templates.get(stripped) {
                    return Ok(content.clone());
                }
            }
        }
        Err(LiquidError::FileNotFound {
            name: name.to_string(),
        })
    }
}

/// Mutable state shared across a single render pass: cycle counters,
/// for-loop `offset:continue` positions, the forloop metadata stack, and
/// cached parsed partials.
pub struct Registers {
    pub cycle_state: HashMap<String, usize>,
    /// `offset:continue` state per for-loop site.
    /// Keyed by `Node::For::offset_slot`, a u32 derived at parse time from the loop's
    /// `(var, iterable)` identity via FxHash.  Using HashMap<u32, usize> instead of
    /// HashMap<String, usize> eliminates the per-render `format!("{}-{:?}", ...)` that
    /// was ~13% of profile samples — integer keys hash in one instruction with no alloc.
    pub for_offsets: HashMap<u32, usize>,
    pub forloop_stack: SmallVec<[Value; 8]>,
    pub cached_partials: HashMap<String, Arc<[crate::ast::Node]>>,
}

impl Default for Registers {
    fn default() -> Self {
        Self::new()
    }
}

impl Registers {
    /// Creates empty registers with no cycle state, offsets, or cached partials.
    pub fn new() -> Self {
        Registers {
            cycle_state: new_hash_map(),
            for_offsets: new_hash_map(),
            forloop_stack: SmallVec::new(),
            cached_partials: new_hash_map(),
        }
    }
}

/// The rendering context: scope stack, environments, registers, counters,
/// interrupts, filesystem, and configuration flags. Created fresh for each
/// top-level render call and cloned (with isolation) for `render` tag invocations.
pub struct Context<'fs> {
    pub scopes: SmallVec<[IndexMap<String, Value>; 8]>,
    pub environments: SmallVec<[Arc<IndexMap<String, Value>>; 4]>,
    pub static_environments: SmallVec<[Arc<IndexMap<String, Value>>; 8]>,
    pub registers: Registers,
    pub counters: HashMap<String, i64>,
    pub interrupts: SmallVec<[Interrupt; 4]>,
    pub depth: usize,
    pub base_scope_depth: usize,
    pub filesystem: Option<&'fs dyn FileSystem>,
    pub strict_mode: bool,
    pub render_errors: bool,
    pub render_depth: usize,
    pub template_name: String,
    pub last_rendered_ifchanged: Option<String>,
    pub disallow_includes: bool,
    pub current_line: u32,
    pub has_binary_output: bool,
    /// Monotonically increasing counter of render steps (node evaluations + loop
    /// iterations). Used by the evaluator to enforce a resource limit and prevent
    /// unbounded CPU consumption from pathological templates.
    pub render_step_count: usize,
}

impl<'fs> Context<'fs> {
    /// Creates a new top-level rendering context with the given assigns,
    /// optional filesystem for partial resolution, and strict-mode flag.
    pub fn new(
        assigns: IndexMap<String, Value>,
        filesystem: Option<&'fs dyn FileSystem>,
        strict_mode: bool,
    ) -> Self {
        Context {
            scopes: smallvec![new_index_map()],
            environments: smallvec![Arc::new(assigns)],
            static_environments: SmallVec::new(),
            registers: Registers::new(),
            counters: new_hash_map(),
            interrupts: SmallVec::new(),
            depth: 0,
            base_scope_depth: 0,
            filesystem,
            strict_mode,
            render_errors: false,
            render_depth: 0,
            template_name: String::new(),
            last_rendered_ifchanged: None,
            disallow_includes: false,
            current_line: 1,
            has_binary_output: false,
            render_step_count: 0,
        }
    }

    /// Resolves a variable through the three-layer scope stack (scopes, then
    /// counters, then environments, then static_environments), returning `Nil` if not found.
    pub fn resolve(&self, name: &str) -> Value {
        for scope in self.scopes.iter().rev() {
            if let Some(val) = scope.get(name) {
                return val.clone();
            }
        }

        // Increment/decrement counters take priority over environment values
        if let Some(val) = self.counters.get(name) {
            return Value::Int(*val);
        }

        for env in self.environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return val.clone();
            }
        }

        for env in self.static_environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return val.clone();
            }
        }

        Value::Nil
    }

    /// Like `resolve` but returns an `Option<&Value>` without cloning.
    /// Does not check counters.
    pub fn resolve_ref(&self, name: &str) -> Option<&Value> {
        for scope in self.scopes.iter().rev() {
            if let Some(val) = scope.get(name) {
                return Some(val);
            }
        }

        for env in self.environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return Some(val);
            }
        }

        for env in self.static_environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return Some(val);
            }
        }

        None
    }

    /// Resolve a variable from the ORIGINAL environment only (not current scope).
    /// Used by include auto-binding to get the initial value before any assigns.
    pub fn resolve_from_environment(&self, name: &str) -> Value {
        for env in self.environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return val.clone();
            }
        }
        for env in self.static_environments.iter().rev() {
            if let Some(val) = env.get(name) {
                return val.clone();
            }
        }
        Value::Nil
    }

    /// Assigns a variable to the base scope (at `base_scope_depth`), not the top scope.
    /// This matches Ruby Liquid's `assign` tag semantics.
    pub fn assign(&mut self, name: String, value: Value) {
        let target_index = if self.scopes.len() > self.base_scope_depth + 1 {
            self.base_scope_depth
        } else {
            self.scopes.len().saturating_sub(1)
        };

        if let Some(scope) = self.scopes.get_mut(target_index) {
            scope.insert(name, value);
        }
    }

    /// Assigns a variable to the top (innermost) scope.
    pub fn assign_local(&mut self, name: String, value: Value) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.insert(name, value);
        }
    }

    /// Assigns to the top scope and returns the insertion index for later indexed access.
    pub fn assign_local_index(&mut self, name: String, value: Value) -> Option<usize> {
        self.scopes
            .last_mut()
            .map(|scope| scope.insert_full(name, value).0)
    }

    /// Updates an existing key in the top scope, or inserts it if missing.
    pub fn set_local(&mut self, name: &str, value: Value) {
        if let Some(scope) = self.scopes.last_mut() {
            if let Some(existing) = scope.get_mut(name) {
                *existing = value;
            } else {
                scope.insert(name.to_string(), value);
            }
        }
    }

    /// Updates a value at a known index in the top scope, avoiding a hash lookup.
    pub fn set_local_at(&mut self, index: usize, value: Value) {
        if let Some(scope) = self.scopes.last_mut() {
            if let Some((_, existing)) = scope.get_index_mut(index) {
                *existing = value;
            }
        }
    }

    /// Removes a key from the top (innermost) scope.
    pub fn remove_from_scope(&mut self, name: &str) {
        if let Some(scope) = self.scopes.last_mut() {
            scope.shift_remove(name);
        }
    }

    /// Pushes a new empty scope onto the scope stack (e.g. for loop or block entry).
    pub fn push_scope(&mut self) {
        self.scopes.push(new_index_map());
    }

    /// Pops the top scope from the stack. The bottom scope is never removed.
    pub fn pop_scope(&mut self) {
        if self.scopes.len() > 1 {
            self.scopes.pop();
        }
    }

    /// Pushes an interrupt (break or continue) onto the interrupt stack.
    pub fn push_interrupt(&mut self, interrupt: Interrupt) {
        self.interrupts.push(interrupt);
    }

    /// Pops the most recent interrupt from the stack, if any.
    pub fn pop_interrupt(&mut self) -> Option<Interrupt> {
        self.interrupts.pop()
    }

    /// Returns `true` if there is at least one pending interrupt.
    pub fn has_interrupt(&self) -> bool {
        !self.interrupts.is_empty()
    }

    /// Returns the current counter value for `name`, then increments it.
    pub fn increment(&mut self, name: &str) -> i64 {
        let val = self.counters.entry(name.to_string()).or_insert(0);
        let current = *val;
        *val += 1;
        current
    }

    /// Decrements the counter for `name`, then returns the new value.
    pub fn decrement(&mut self, name: &str) -> i64 {
        let val = self.counters.entry(name.to_string()).or_insert(0);
        *val -= 1;
        *val
    }

    /// Returns an error if the current nesting depth meets or exceeds `MAX_DEPTH`.
    pub fn check_depth(&self) -> Result<(), LiquidError> {
        if self.depth >= MAX_DEPTH {
            Err(LiquidError::render_at(
                "Nesting too deep",
                self.current_line,
            ))
        } else {
            Ok(())
        }
    }

    /// Creates an isolated child context for `{% render %}` tags. Current environments
    /// become static (read-only) in the child, and a fresh scope/register set is used.
    pub fn create_render_context(
        &self,
        assigns: IndexMap<String, Value>,
        filesystem: Option<&'fs dyn FileSystem>,
    ) -> Context<'fs> {
        let mut static_envs = self.static_environments.clone();
        for env in &self.environments {
            static_envs.push(env.clone());
        }
        Context {
            scopes: smallvec![assigns],
            environments: smallvec![Arc::new(new_index_map())],
            static_environments: static_envs,
            registers: Registers::new(),
            counters: new_hash_map(),
            interrupts: SmallVec::new(),
            depth: self.depth + 1,
            base_scope_depth: 0,
            filesystem: filesystem.or(self.filesystem),
            strict_mode: self.strict_mode,
            render_errors: self.render_errors,
            render_depth: 0,
            template_name: self.template_name.clone(),
            last_rendered_ifchanged: None,
            disallow_includes: self.disallow_includes,
            current_line: 1,
            has_binary_output: false,
            render_step_count: self.render_step_count,
        }
    }

    /// Merges extra assigns into the current context for `{% include %}` tags,
    /// increments depth, and returns `self` for continued use.
    pub fn create_include_context(&mut self, extra_assigns: IndexMap<String, Value>) -> &mut Self {
        for (k, v) in extra_assigns {
            self.assign(k, v);
        }
        self.depth += 1;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fastmap::new_index_map;

    fn make_ctx() -> Context<'static> {
        let assigns = new_index_map();
        Context::new(assigns, None, false)
    }

    fn make_ctx_with(pairs: Vec<(&str, Value)>) -> Context<'static> {
        let mut assigns = new_index_map();
        for (k, v) in pairs {
            assigns.insert(k.to_string(), v);
        }
        Context::new(assigns, None, false)
    }

    #[test]
    fn counters_separate_from_assigns() {
        let mut ctx = make_ctx();

        let val = ctx.increment("counter");
        assert_eq!(val, 0);
        let val2 = ctx.increment("counter");
        assert_eq!(val2, 1);

        ctx.assign("other_var".to_string(), Value::String("hello".to_string()));
        assert_eq!(ctx.resolve("other_var"), Value::String("hello".to_string()));
        assert_eq!(ctx.resolve("counter"), Value::Int(2));
    }

    #[test]
    fn resolve_finds_environment_variable() {
        let ctx = make_ctx_with(vec![("x", Value::Int(42))]);
        assert_eq!(ctx.resolve("x"), Value::Int(42));
    }

    #[test]
    fn assign_writes_to_base_scope_not_top() {
        let mut ctx = make_ctx();
        ctx.push_scope();
        ctx.push_scope();

        ctx.assign("x".to_string(), Value::Int(99));

        assert_eq!(ctx.scopes[0].get("x"), Some(&Value::Int(99)));

        let top = ctx.scopes.last().unwrap();
        assert_eq!(top.get("x"), None);
    }

    #[test]
    fn assign_local_writes_to_top_scope() {
        let mut ctx = make_ctx();
        ctx.push_scope();

        ctx.assign_local("y".to_string(), Value::Int(10));

        let top = ctx.scopes.last().unwrap();
        assert_eq!(top.get("y"), Some(&Value::Int(10)));
    }

    #[test]
    fn local_scope_searched_top_to_bottom() {
        let mut ctx = make_ctx();
        ctx.assign("x".to_string(), Value::Int(1));
        ctx.push_scope();
        ctx.assign_local("x".to_string(), Value::Int(2));

        assert_eq!(ctx.resolve("x"), Value::Int(2));

        ctx.pop_scope();
        assert_eq!(ctx.resolve("x"), Value::Int(1));
    }

    #[test]
    fn increment_returns_current_then_increments() {
        let mut ctx = make_ctx();
        assert_eq!(ctx.increment("x"), 0);
        assert_eq!(ctx.increment("x"), 1);
        assert_eq!(ctx.increment("x"), 2);
    }

    #[test]
    fn decrement_decrements_then_returns() {
        let mut ctx = make_ctx();
        assert_eq!(ctx.decrement("x"), -1);
        assert_eq!(ctx.decrement("x"), -2);
        assert_eq!(ctx.decrement("x"), -3);
    }

    #[test]
    fn increment_and_decrement_share_counter() {
        let mut ctx = make_ctx();
        ctx.increment("x");
        ctx.increment("x");
        assert_eq!(ctx.decrement("x"), 1);
    }

    #[test]
    fn counters_resolved_before_environments() {
        let mut ctx = make_ctx_with(vec![("x", Value::String("env".to_string()))]);
        ctx.increment("x");
        assert_eq!(ctx.resolve("x"), Value::Int(1));
    }

    #[test]
    fn resolution_order_scopes_then_counters_then_environments_then_static() {
        let mut env = new_index_map();
        env.insert("v".to_string(), Value::String("env".to_string()));
        let mut ctx = Context::new(env, None, false);

        assert_eq!(ctx.resolve("v"), Value::String("env".to_string()));

        ctx.increment("v");
        assert_eq!(ctx.resolve("v"), Value::Int(1));

        ctx.assign("v".to_string(), Value::String("scope".to_string()));
        assert_eq!(ctx.resolve("v"), Value::String("scope".to_string()));
    }

    #[test]
    fn push_pop_scope() {
        let mut ctx = make_ctx();
        assert_eq!(ctx.scopes.len(), 1);
        ctx.push_scope();
        assert_eq!(ctx.scopes.len(), 2);
        ctx.pop_scope();
        assert_eq!(ctx.scopes.len(), 1);
        ctx.pop_scope();
        assert_eq!(ctx.scopes.len(), 1);
    }

    #[test]
    fn interrupts_push_pop() {
        let mut ctx = make_ctx();
        assert!(!ctx.has_interrupt());
        ctx.push_interrupt(Interrupt::Break);
        assert!(ctx.has_interrupt());
        let intr = ctx.pop_interrupt();
        assert!(matches!(intr, Some(Interrupt::Break)));
        assert!(!ctx.has_interrupt());
    }

    #[test]
    fn check_depth_enforces_max() {
        let mut ctx = make_ctx();
        ctx.depth = MAX_DEPTH;
        assert!(ctx.check_depth().is_err());
        ctx.depth = MAX_DEPTH - 1;
        assert!(ctx.check_depth().is_ok());
    }

    #[test]
    fn render_context_isolates_scope() {
        let ctx = make_ctx_with(vec![("x", Value::Int(1))]);

        let child_assigns = new_index_map();
        let child = ctx.create_render_context(child_assigns, None);

        assert_eq!(child.resolve("x"), Value::Int(1));

        assert_eq!(child.resolve("nonexistent"), Value::Nil);

        assert_eq!(child.depth, 1);

        assert!(child.scopes.len() == 1);
    }

    #[test]
    fn render_context_environments_become_static() {
        let ctx = make_ctx_with(vec![("env_var", Value::String("val".to_string()))]);

        let child = ctx.create_render_context(new_index_map(), None);

        assert!(!child.static_environments.is_empty());
        assert_eq!(child.resolve("env_var"), Value::String("val".to_string()));
    }

    #[test]
    fn remove_from_scope() {
        let mut ctx = make_ctx();
        ctx.assign_local("x".to_string(), Value::Int(5));
        assert_eq!(ctx.resolve("x"), Value::Int(5));
        ctx.remove_from_scope("x");
        assert_eq!(ctx.resolve("x"), Value::Nil);
    }

    #[test]
    fn set_local_updates_existing() {
        let mut ctx = make_ctx();
        ctx.assign_local("x".to_string(), Value::Int(1));
        ctx.set_local("x", Value::Int(2));
        assert_eq!(ctx.resolve("x"), Value::Int(2));
    }

    #[test]
    fn set_local_inserts_if_missing() {
        let mut ctx = make_ctx();
        ctx.set_local("new_var", Value::Int(42));
        assert_eq!(ctx.resolve("new_var"), Value::Int(42));
    }

    #[test]
    fn map_filesystem_resolves_with_extension() {
        let mut templates = new_hash_map();
        templates.insert("snippet".to_string(), "content".to_string());
        let fs = MapFileSystem::new(templates);

        assert!(fs.read_template("snippet").is_ok());
        assert!(fs.read_template("snippet.liquid").is_ok());
    }

    #[test]
    fn map_filesystem_not_found() {
        let templates = new_hash_map();
        let fs = MapFileSystem::new(templates);
        assert!(fs.read_template("missing").is_err());
    }

    #[test]
    fn resolve_ref_skips_counters() {
        let mut ctx = make_ctx();
        ctx.increment("x");
        assert_eq!(ctx.resolve_ref("x"), None);
    }

    #[test]
    fn resolve_ref_finds_scope_and_env() {
        let mut ctx = make_ctx_with(vec![("env_key", Value::Int(10))]);
        assert_eq!(ctx.resolve_ref("env_key"), Some(&Value::Int(10)));

        ctx.assign("scope_key".to_string(), Value::Int(20));
        assert_eq!(ctx.resolve_ref("scope_key"), Some(&Value::Int(20)));
    }

    #[test]
    fn static_environments_resolved_last() {
        let mut ctx = make_ctx();
        let mut static_env = new_index_map();
        static_env.insert("s".to_string(), Value::String("static".to_string()));
        ctx.static_environments.push(Arc::new(static_env));

        assert_eq!(ctx.resolve("s"), Value::String("static".to_string()));

        ctx.assign("s".to_string(), Value::String("local".to_string()));
        assert_eq!(ctx.resolve("s"), Value::String("local".to_string()));
    }
}
