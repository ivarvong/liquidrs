defmodule LiquidRs do
  @moduledoc """
  Shopify Liquid template renderer powered by a Rust NIF.

  Provides compile, render, and combined compile-and-render functions for
  processing Liquid templates. Templates can be compiled once and rendered
  multiple times with different assigns for optimal performance.

  ## Usage

      # One-shot compile and render
      {:ok, output} = LiquidRs.compile_and_render("Hello {{ name }}!", %{"name" => "World"})

      # Separate compile and render (reuse compiled template)
      {:ok, template} = LiquidRs.compile("Hello {{ name }}!")
      {:ok, output} = LiquidRs.render(template, %{"name" => "Alice"})

      # With partials for render/include tags
      {:ok, template} = LiquidRs.compile("{% render 'header' %}")
      {:ok, output} = LiquidRs.render_with_filesystem(template, assigns, %{"header" => "<h1>Hi</h1>"})

  ## Error Handling

  All functions return `{:ok, result}` or `{:error, reason}`. Bang variants
  (`compile!/1`, `render!/2`, etc.) raise `LiquidRs.Error` on failure.

  ## Error Modes

  - Default mode: syntax errors return `{:error, reason}`, undefined variables resolve to nil
  - **Strict** (`compile_and_render_strict/2`): undefined variables and syntax issues return errors
  - **Lax** (`compile_and_render_lax/2`): errors render inline as `Liquid error: ...`
  """

  use Rustler, otp_app: :liquidrs, crate: "liquid_nif"

  @typedoc "A compiled Liquid template reference, safe to share across processes."
  @opaque template :: reference()

  @doc """
  Set a frozen timestamp for deterministic `date` filter output.

  Used by the spec runner to freeze `"now"` / `"today"` to a known value.
  Pass `0` to unfreeze and use real wall-clock time.
  """
  @spec set_frozen_now(integer()) :: :ok
  def set_frozen_now(_timestamp), do: :erlang.nif_error(:not_loaded)

  @doc """
  Compile a Liquid template source string into a reusable template reference.

  The returned reference can be passed to `render/2` or `render_with_filesystem/3`
  multiple times without re-parsing. Compiled templates are immutable and safe to
  share across processes via `persistent_term` or ETS.

  ## Example

      {:ok, template} = LiquidRs.compile("Hello {{ name }}!")
  """
  @spec compile(binary()) :: {:ok, template()} | {:error, binary()}
  def compile(_source), do: :erlang.nif_error(:not_loaded)

  @doc """
  Compile a Liquid template, raising `LiquidRs.Error` on failure.

  ## Example

      template = LiquidRs.compile!("Hello {{ name }}!")
  """
  @spec compile!(binary()) :: template()
  def compile!(source) do
    case compile(source) do
      {:ok, template} -> template
      {:error, reason} -> raise LiquidRs.Error, message: reason
    end
  end

  @doc """
  Render a previously compiled template with the given assigns.

  ## Example

      {:ok, template} = LiquidRs.compile("Hello {{ name }}!")
      {:ok, "Hello World!"} = LiquidRs.render(template, %{"name" => "World"})
  """
  @spec render(template(), map()) :: {:ok, binary()} | {:error, binary()}
  def render(_template_ref, _assigns), do: :erlang.nif_error(:not_loaded)

  @doc """
  Render a previously compiled template, raising `LiquidRs.Error` on failure.
  """
  @spec render!(template(), map()) :: binary()
  def render!(template, assigns) do
    case render(template, assigns) do
      {:ok, output} -> output
      {:error, reason} -> raise LiquidRs.Error, message: reason
    end
  end

  @doc """
  Compile and render a template in a single call.

  Equivalent to calling `compile/1` followed by `render/2`, but avoids
  creating an intermediate reference when the template will only be used once.
  """
  @spec compile_and_render(binary(), map()) :: {:ok, binary()} | {:error, binary()}
  def compile_and_render(_source, _assigns), do: :erlang.nif_error(:not_loaded)

  @doc """
  Compile and render a template, raising `LiquidRs.Error` on failure.
  """
  @spec compile_and_render!(binary(), map()) :: binary()
  def compile_and_render!(source, assigns) do
    case compile_and_render(source, assigns) do
      {:ok, output} -> output
      {:error, reason} -> raise LiquidRs.Error, message: reason
    end
  end

  @doc """
  Compile and render in lax mode: errors are rendered inline as `Liquid error: ...`
  instead of returning `{:error, message}`.
  """
  @spec compile_and_render_lax(binary(), map()) :: {:ok, binary()} | {:error, binary()}
  def compile_and_render_lax(_source, _assigns), do: :erlang.nif_error(:not_loaded)

  @doc """
  Compile and render in strict mode: undefined variables and syntax issues return errors.
  """
  @spec compile_and_render_strict(binary(), map()) :: {:ok, binary()} | {:error, binary()}
  def compile_and_render_strict(_source, _assigns), do: :erlang.nif_error(:not_loaded)

  @doc """
  Render a compiled template with assigns and a filesystem map for partials.

  The `partials` map provides template source strings keyed by partial name,
  used to resolve `{% render 'name' %}` and `{% include 'name' %}` tags.

  ## Example

      {:ok, tmpl} = LiquidRs.compile("{% render 'header' %} Content")
      {:ok, output} = LiquidRs.render_with_filesystem(
        tmpl,
        %{"title" => "Home"},
        %{"header" => "<h1>{{ title }}</h1>"}
      )
  """
  @spec render_with_filesystem(template(), map(), map()) :: {:ok, binary()} | {:error, binary()}
  def render_with_filesystem(_template_ref, _assigns, _partials),
    do: :erlang.nif_error(:not_loaded)

  @doc """
  Render with filesystem, raising `LiquidRs.Error` on failure.
  """
  @spec render_with_filesystem!(template(), map(), map()) :: binary()
  def render_with_filesystem!(template, assigns, partials) do
    case render_with_filesystem(template, assigns, partials) do
      {:ok, output} -> output
      {:error, reason} -> raise LiquidRs.Error, message: reason
    end
  end

  @doc """
  Render with filesystem in lax mode: errors are rendered inline.
  """
  @spec render_with_filesystem_lax(template(), map(), map()) ::
          {:ok, binary()} | {:error, binary()}
  def render_with_filesystem_lax(_template_ref, _assigns, _partials),
    do: :erlang.nif_error(:not_loaded)
end
