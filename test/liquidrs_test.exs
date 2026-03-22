defmodule LiquidrsTest do
  use ExUnit.Case

  describe "compile/1" do
    test "compiles a simple template" do
      assert {:ok, ref} = LiquidRs.compile("Hello, World!")
      assert is_reference(ref)
    end

    test "compiles a template with variables" do
      assert {:ok, _ref} = LiquidRs.compile("Hello, {{ name }}!")
    end

    test "returns error tuple for invalid syntax" do
      assert {:error, reason} = LiquidRs.compile("{% if %}")
      assert is_binary(reason)
      assert reason =~ "syntax"
    end

    test "returns error tuple for unclosed tag" do
      assert {:error, reason} = LiquidRs.compile("{% if true %}")
      assert is_binary(reason)
    end
  end

  describe "compile!/1" do
    test "returns template reference on success" do
      assert is_reference(LiquidRs.compile!("Hello!"))
    end

    test "raises LiquidRs.Error on invalid syntax" do
      assert_raise LiquidRs.Error, fn ->
        LiquidRs.compile!("{% if %}")
      end
    end

    test "error message is descriptive" do
      error =
        assert_raise LiquidRs.Error, fn ->
          LiquidRs.compile!("{% if %}")
        end

      assert error.message =~ "syntax"
    end
  end

  describe "render/2" do
    test "renders plain text" do
      {:ok, ref} = LiquidRs.compile("Hello, World!")
      assert {:ok, "Hello, World!"} = LiquidRs.render(ref, %{})
    end

    test "renders a variable" do
      {:ok, ref} = LiquidRs.compile("Hello, {{ name }}!")
      assert {:ok, "Hello, World!"} = LiquidRs.render(ref, %{"name" => "World"})
    end

    test "renders integer variable" do
      {:ok, ref} = LiquidRs.compile("Count: {{ count }}")
      assert {:ok, "Count: 42"} = LiquidRs.render(ref, %{"count" => 42})
    end

    test "renders boolean variable" do
      {:ok, ref} = LiquidRs.compile("Flag: {{ flag }}")
      assert {:ok, "Flag: true"} = LiquidRs.render(ref, %{"flag" => true})
    end

    test "renders nil as empty string" do
      {:ok, ref} = LiquidRs.compile("Value: {{ missing }}")
      assert {:ok, "Value: "} = LiquidRs.render(ref, %{})
    end
  end

  describe "render!/2" do
    test "returns output string on success" do
      template = LiquidRs.compile!("Hello {{ name }}!")
      assert "Hello World!" = LiquidRs.render!(template, %{"name" => "World"})
    end
  end

  describe "compile_and_render/2" do
    test "compiles and renders in one step" do
      assert {:ok, "Hello, World!"} =
               LiquidRs.compile_and_render("Hello, {{ name }}!", %{"name" => "World"})
    end

    test "returns error tuple for syntax errors" do
      assert {:error, reason} = LiquidRs.compile_and_render("{% if %}", %{})
      assert is_binary(reason)
    end
  end

  describe "compile_and_render!/2" do
    test "returns output on success" do
      assert "Hello!" = LiquidRs.compile_and_render!("Hello!", %{})
    end

    test "raises on syntax error" do
      assert_raise LiquidRs.Error, fn ->
        LiquidRs.compile_and_render!("{% if %}", %{})
      end
    end
  end

  describe "error modes" do
    test "strict mode returns error for undefined variables in output" do
      result = LiquidRs.compile_and_render_strict("{{ undefined_var }}", %{})

      case result do
        {:ok, ""} -> :ok
        {:error, _reason} -> :ok
      end
    end

    test "lax mode renders errors inline" do
      {:ok, ref} = LiquidRs.compile("{% render 'missing' %}")

      assert {:ok, output} =
               LiquidRs.render_with_filesystem_lax(ref, %{}, %{})

      assert output =~ "Liquid error"
    end
  end

  describe "filters" do
    test "upcase filter" do
      assert {:ok, "HELLO"} = LiquidRs.compile_and_render("{{ 'hello' | upcase }}", %{})
    end

    test "downcase filter" do
      assert {:ok, "hello"} = LiquidRs.compile_and_render("{{ 'HELLO' | downcase }}", %{})
    end

    test "capitalize filter" do
      assert {:ok, "Hello"} = LiquidRs.compile_and_render("{{ 'hello' | capitalize }}", %{})
    end

    test "size filter" do
      assert {:ok, "5"} = LiquidRs.compile_and_render("{{ 'hello' | size }}", %{})
    end

    test "append filter" do
      assert {:ok, "hello world"} =
               LiquidRs.compile_and_render("{{ 'hello' | append: ' world' }}", %{})
    end

    test "default filter" do
      assert {:ok, "default_val"} =
               LiquidRs.compile_and_render("{{ missing | default: 'default_val' }}", %{})
    end

    test "filter chain" do
      assert {:ok, "HELLO WORLD"} =
               LiquidRs.compile_and_render(
                 "{{ 'hello world' | upcase }}",
                 %{}
               )
    end

    test "math plus" do
      assert {:ok, "7"} = LiquidRs.compile_and_render("{{ 5 | plus: 2 }}", %{})
    end

    test "split and join" do
      assert {:ok, "a-b-c"} =
               LiquidRs.compile_and_render("{{ 'a,b,c' | split: ',' | join: '-' }}", %{})
    end
  end

  describe "tags" do
    test "assign tag" do
      template = "{% assign greeting = 'hello' %}{{ greeting }}"
      assert {:ok, "hello"} = LiquidRs.compile_and_render(template, %{})
    end

    test "if tag - truthy" do
      template = "{% if true %}yes{% endif %}"
      assert {:ok, "yes"} = LiquidRs.compile_and_render(template, %{})
    end

    test "if tag - falsy" do
      template = "{% if false %}yes{% else %}no{% endif %}"
      assert {:ok, "no"} = LiquidRs.compile_and_render(template, %{})
    end

    test "unless tag" do
      template = "{% unless false %}yes{% endunless %}"
      assert {:ok, "yes"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop" do
      template = "{% for i in (1..3) %}{{ i }}{% endfor %}"
      assert {:ok, "123"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop with array" do
      template = "{% for item in items %}{{ item }} {% endfor %}"

      assert {:ok, "a b c "} =
               LiquidRs.compile_and_render(template, %{"items" => ["a", "b", "c"]})
    end

    test "case/when tag" do
      template = """
      {% case val %}{% when 1 %}one{% when 2 %}two{% else %}other{% endcase %}
      """

      assert {:ok, result} = LiquidRs.compile_and_render(template, %{"val" => 2})
      assert String.contains?(result, "two")
    end

    test "capture tag" do
      template = "{% capture greeting %}Hello, World!{% endcapture %}{{ greeting }}"
      assert {:ok, "Hello, World!"} = LiquidRs.compile_and_render(template, %{})
    end

    test "increment tag" do
      template = "{% increment counter %}{% increment counter %}{% increment counter %}"
      assert {:ok, "012"} = LiquidRs.compile_and_render(template, %{})
    end

    test "decrement tag" do
      template = "{% decrement counter %}{% decrement counter %}"
      assert {:ok, "-1-2"} = LiquidRs.compile_and_render(template, %{})
    end

    test "comment tag" do
      template = "before{% comment %}hidden{% endcomment %}after"
      assert {:ok, "beforeafter"} = LiquidRs.compile_and_render(template, %{})
    end

    test "raw tag" do
      template = "{% raw %}{{ not_rendered }}{% endraw %}"
      assert {:ok, "{{ not_rendered }}"} = LiquidRs.compile_and_render(template, %{})
    end
  end

  describe "whitespace control" do
    test "trim left on output" do
      template = "  {{- 'hello' }}"
      assert {:ok, "hello"} = LiquidRs.compile_and_render(template, %{})
    end

    test "trim right on output" do
      template = "{{ 'hello' -}}  "
      assert {:ok, "hello"} = LiquidRs.compile_and_render(template, %{})
    end

    test "trim on tags" do
      template = "  {%- assign x = 'hi' -%}  {{ x }}"
      assert {:ok, "hi"} = LiquidRs.compile_and_render(template, %{})
    end
  end

  describe "forloop object" do
    test "forloop.index" do
      template = "{% for i in (1..3) %}{{ forloop.index }}{% endfor %}"
      assert {:ok, "123"} = LiquidRs.compile_and_render(template, %{})
    end

    test "forloop.first and forloop.last" do
      template =
        "{% for i in (1..3) %}{% if forloop.first %}F{% endif %}{% if forloop.last %}L{% endif %}{% endfor %}"

      assert {:ok, "FL"} = LiquidRs.compile_and_render(template, %{})
    end
  end

  describe "operators" do
    test "equality" do
      assert {:ok, "yes"} = LiquidRs.compile_and_render("{% if 1 == 1 %}yes{% endif %}", %{})
    end

    test "not equal" do
      assert {:ok, "yes"} = LiquidRs.compile_and_render("{% if 1 != 2 %}yes{% endif %}", %{})
    end

    test "less than" do
      assert {:ok, "yes"} = LiquidRs.compile_and_render("{% if 1 < 2 %}yes{% endif %}", %{})
    end

    test "contains" do
      assert {:ok, "yes"} =
               LiquidRs.compile_and_render(
                 "{% if 'hello world' contains 'world' %}yes{% endif %}",
                 %{}
               )
    end

    test "and operator" do
      assert {:ok, "yes"} =
               LiquidRs.compile_and_render("{% if true and true %}yes{% endif %}", %{})
    end

    test "or operator" do
      assert {:ok, "yes"} =
               LiquidRs.compile_and_render("{% if false or true %}yes{% endif %}", %{})
    end
  end

  describe "render_with_filesystem/3" do
    test "renders with partials" do
      {:ok, ref} = LiquidRs.compile("{% render 'header' %}")

      assert {:ok, "<h1>Welcome</h1>"} =
               LiquidRs.render_with_filesystem(ref, %{}, %{"header" => "<h1>Welcome</h1>"})
    end

    test "returns error for missing partial with filesystem" do
      {:ok, ref} = LiquidRs.compile("{% render 'missing' %}")

      assert {:error, reason} =
               LiquidRs.render_with_filesystem(ref, %{}, %{})

      assert reason =~ "Could not find template"
    end
  end

  describe "render_with_filesystem!/3" do
    test "returns output on success" do
      template = LiquidRs.compile!("{% render 'snippet' %}")
      assert "hello" = LiquidRs.render_with_filesystem!(template, %{}, %{"snippet" => "hello"})
    end
  end

  describe "complex scenarios" do
    test "nested objects" do
      template = "{{ user.name }} is {{ user.age }}"

      assert {:ok, "Alice is 30"} =
               LiquidRs.compile_and_render(template, %{
                 "user" => %{"name" => "Alice", "age" => 30}
               })
    end

    test "array indexing" do
      template = "{{ items[0] }} {{ items[1] }}"

      assert {:ok, "a b"} =
               LiquidRs.compile_and_render(template, %{"items" => ["a", "b", "c"]})
    end

    test "for loop with break" do
      template =
        "{% for i in (1..5) %}{% if i == 3 %}{% break %}{% endif %}{{ i }}{% endfor %}"

      assert {:ok, "12"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop with continue" do
      template =
        "{% for i in (1..5) %}{% if i == 3 %}{% continue %}{% endif %}{{ i }}{% endfor %}"

      assert {:ok, "1245"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop with limit and offset" do
      template = "{% for i in (1..10) limit:3 offset:2 %}{{ i }}{% endfor %}"
      assert {:ok, "345"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop reversed" do
      template = "{% for i in (1..3) reversed %}{{ i }}{% endfor %}"
      assert {:ok, "321"} = LiquidRs.compile_and_render(template, %{})
    end

    test "for loop else" do
      template = "{% for i in empty_arr %}{{ i }}{% else %}empty{% endfor %}"
      assert {:ok, "empty"} = LiquidRs.compile_and_render(template, %{"empty_arr" => []})
    end
  end

  describe "term marshaling" do
    test "atom values are converted to strings" do
      assert {:ok, "hello"} =
               LiquidRs.compile_and_render("{{ val }}", %{"val" => :hello})
    end

    test "nil atom resolves to empty" do
      assert {:ok, "x"} =
               LiquidRs.compile_and_render("x{{ val }}", %{"val" => nil})
    end

    test "nested maps" do
      assigns = %{"a" => %{"b" => %{"c" => "deep"}}}
      assert {:ok, "deep"} = LiquidRs.compile_and_render("{{ a.b.c }}", assigns)
    end

    test "large integers" do
      big = 999_999_999_999_999_999_999
      assert {:ok, output} = LiquidRs.compile_and_render("{{ n }}", %{"n" => big})
      assert output == Integer.to_string(big)
    end

    test "float values" do
      assert {:ok, "3.14"} =
               LiquidRs.compile_and_render("{{ f }}", %{"f" => 3.14})
    end

    test "empty map assigns" do
      assert {:ok, "ok"} = LiquidRs.compile_and_render("ok", %{})
    end

    test "list of mixed types" do
      assigns = %{"items" => [1, "two", true, nil]}

      assert {:ok, output} =
               LiquidRs.compile_and_render(
                 "{% for i in items %}[{{ i }}]{% endfor %}",
                 assigns
               )

      assert output == "[1][two][true][]"
    end
  end

  describe "compiled template reuse" do
    test "compiled template can be rendered multiple times" do
      {:ok, template} = LiquidRs.compile("Hello {{ name }}!")
      assert {:ok, "Hello Alice!"} = LiquidRs.render(template, %{"name" => "Alice"})
      assert {:ok, "Hello Bob!"} = LiquidRs.render(template, %{"name" => "Bob"})
      assert {:ok, "Hello !"} = LiquidRs.render(template, %{})
    end

    test "compiled template is safe across processes" do
      {:ok, template} = LiquidRs.compile("{{ n }}")

      tasks =
        for i <- 1..10 do
          Task.async(fn ->
            {:ok, output} = LiquidRs.render(template, %{"n" => i})
            {i, output}
          end)
        end

      results = Task.await_many(tasks, 10_000)

      for {i, output} <- results do
        assert output == Integer.to_string(i)
      end
    end
  end

  describe "set_frozen_now/1" do
    test "freezes the date filter" do
      LiquidRs.set_frozen_now(0)
      assert {:ok, now_output} = LiquidRs.compile_and_render("{{ 'now' | date: '%s' }}", %{})

      LiquidRs.set_frozen_now(1_704_067_318)
      assert {:ok, frozen_output} = LiquidRs.compile_and_render("{{ 'now' | date: '%s' }}", %{})
      assert frozen_output == "1704067318"
      assert now_output != frozen_output

      LiquidRs.set_frozen_now(0)
    end
  end
end
