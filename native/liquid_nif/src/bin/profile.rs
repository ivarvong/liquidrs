/// Profiling binary — runs hot render loops so samply can collect a representative profile.
/// Build with: cargo build --release --bin profile
/// Profile with: samply record ./target/release/profile
use liquid_nif::fastmap::new_index_map;
use liquid_nif::runtime::context::Context;
use liquid_nif::runtime::evaluator;
use liquid_nif::value::Value;
use std::sync::Arc;

fn render(
    nodes: &Arc<[liquid_nif::ast::Node]>,
    assigns: liquid_nif::fastmap::IndexMap<String, Value>,
) {
    let mut ctx = Context::new(assigns, None, false);
    std::hint::black_box(evaluator::render(nodes, &mut ctx).unwrap());
}

fn main() {
    let iters = 500_000usize;

    // for loop (100) — allocation-heavy, exercises loop body
    let for100 =
        Arc::from(liquid_nif::parser::parse("{% for i in (1..100) %}{{ i }}{% endfor %}").unwrap());

    // nested for — exercises parentloop, forloop object, nested scopes
    let nested = Arc::from(
        liquid_nif::parser::parse(
            "{% for i in (1..10) %}{% for j in (1..10) %}{{ i }}.{{ j }} {% endfor %}{% endfor %}",
        )
        .unwrap(),
    );

    // object iteration — exercises lookup_str, key encoding, Arc pair alloc
    let obj_iter = Arc::from(
        liquid_nif::parser::parse("{% for kv in obj %}{{ kv[0] }}={{ kv[1] }} {% endfor %}")
            .unwrap(),
    );
    let mut obj_map = new_index_map();
    for i in 0..20usize {
        obj_map.insert(format!("key{i}"), Value::Int(i as i64));
    }
    let obj_val = Value::Object(Arc::new(obj_map));

    // assign + variable lookup — exercises scope stack, assign path
    let assigns10_src = (1..=10)
        .map(|i| format!("{{% assign v{i} = {i} %}}"))
        .collect::<Vec<_>>()
        .join("")
        + "{{ v10 }}";
    let assigns10 = Arc::from(liquid_nif::parser::parse(&assigns10_src).unwrap());

    // sort filter — exercises Schwartzian transform, comparator
    let sort_nodes =
        Arc::from(liquid_nif::parser::parse("{{ items | sort | reverse | first }}").unwrap());
    let items_val = Value::Array(Arc::from((1i64..=100).map(Value::Int).collect::<Vec<_>>()));

    eprintln!("Running {} iterations each across 5 workloads...", iters);

    // Weight roughly by real-world importance
    for _ in 0..iters {
        render(&for100, new_index_map());
    }
    for _ in 0..(iters / 5) {
        render(&nested, new_index_map());
    }
    for _ in 0..(iters / 3) {
        let mut a = new_index_map();
        a.insert("obj".to_string(), obj_val.clone());
        render(&obj_iter, a);
    }
    for _ in 0..(iters / 2) {
        render(&assigns10, new_index_map());
    }
    for _ in 0..(iters / 3) {
        let mut a = new_index_map();
        a.insert("items".to_string(), items_val.clone());
        render(&sort_nodes, a);
    }

    eprintln!("Done.");
}
