defmodule BenchSolid do
  @frozen_now 1_704_067_318
  @default_case_names [
    "empty_small_assigns",
    "empty_blog_assigns",
    "empty_product_grid_assigns",
    "empty_product_grid_assigns_x10",
    "empty_product_grid_assigns_x50",
    "empty_product_grid_assigns_x100",
    "single_lookup_blog_assigns",
    "bench_blog_listing",
    "bench_product_grid",
    "bench_product_grid_x10",
    "bench_product_grid_x50",
    "bench_product_grid_x100"
  ]

  def run(selected_names \\ @default_case_names) do
    LiquidRs.set_frozen_now(@frozen_now)

    cases =
      selected_names
      |> normalize_selected_names()
      |> Enum.map(&build_case!/1)
      |> Enum.map(&verify_case!/1)

    print_case_overview(cases)

    inputs =
      Map.new(cases, fn bench_case ->
        {bench_case.name,
         %{
           template: bench_case.template,
           assigns: bench_case.assigns,
           liquidrs_ref: bench_case.liquidrs_ref,
           solid_template: bench_case.solid_template
         }}
      end)

    Benchee.run(
      %{
        "LiquidRs compile+render" => fn %{template: template, assigns: assigns} ->
          case LiquidRs.compile_and_render(template, assigns) do
            {:ok, output} -> output
            {:error, reason} -> raise "LiquidRs compile+render failed: #{reason}"
          end
        end,
        "Solid parse+render" => fn %{template: template, assigns: assigns} ->
          template
          |> Solid.parse!()
          |> Solid.render!(assigns)
          |> IO.iodata_to_binary()
        end,
        "LiquidRs render" => fn %{liquidrs_ref: ref, assigns: assigns} ->
          case LiquidRs.render(ref, assigns) do
            {:ok, output} -> output
            {:error, reason} -> raise "LiquidRs render failed: #{reason}"
          end
        end,
        "Solid render" => fn %{solid_template: compiled, assigns: assigns} ->
          compiled
          |> Solid.render!(assigns)
          |> IO.iodata_to_binary()
        end
      },
      inputs: inputs,
      parallel: 1,
      time: 2,
      warmup: 1,
      memory_time: 1,
      print: [fast_warning: false]
    )
  end

  defp normalize_selected_names([]), do: @default_case_names
  defp normalize_selected_names(names), do: names

  defp build_case!("empty_small_assigns") do
    build_synthetic_case("empty_small_assigns", "", %{"name" => "world"})
  end

  defp build_case!("empty_blog_assigns") do
    spec = load_spec!("bench_blog_listing")
    build_synthetic_case("empty_blog_assigns", "", spec.assigns)
  end

  defp build_case!("single_lookup_blog_assigns") do
    spec = load_spec!("bench_blog_listing")
    build_synthetic_case("single_lookup_blog_assigns", "{{ blog.title }}", spec.assigns)
  end

  defp build_case!("empty_product_grid_assigns") do
    spec = load_spec!("bench_product_grid")
    build_synthetic_case("empty_product_grid_assigns", "", spec.assigns)
  end

  defp build_case!("empty_product_grid_assigns_x10"),
    do: build_empty_scaled_product_grid_case!(10)

  defp build_case!("empty_product_grid_assigns_x50"),
    do: build_empty_scaled_product_grid_case!(50)

  defp build_case!("empty_product_grid_assigns_x100"),
    do: build_empty_scaled_product_grid_case!(100)

  defp build_case!("bench_product_grid_x10"), do: build_scaled_product_grid_case!(10)
  defp build_case!("bench_product_grid_x50"), do: build_scaled_product_grid_case!(50)
  defp build_case!("bench_product_grid_x100"), do: build_scaled_product_grid_case!(100)
  defp build_case!("grid_static_x100"), do: build_grid_variant_case!("grid_static_x100")
  defp build_case!("grid_lookup_x100"), do: build_grid_variant_case!("grid_lookup_x100")
  defp build_case!("grid_filters_x100"), do: build_grid_variant_case!("grid_filters_x100")

  defp build_case!(name) do
    spec = load_spec!(name)
    build_case_from_spec(spec)
  end

  defp build_synthetic_case(name, template, assigns) do
    %{
      kind: :synthetic,
      name: name,
      source: "synthetic",
      template: template,
      assigns: assigns,
      expected: nil
    }
  end

  defp build_case_from_spec(spec) do
    %{
      kind: :spec,
      name: spec.name,
      source: spec.source,
      template: spec.template,
      assigns: spec.assigns,
      expected: spec.expected
    }
  end

  defp build_scaled_product_grid_case!(multiplier) do
    spec = load_spec!("bench_product_grid")

    %{
      kind: :synthetic,
      name: "bench_product_grid_x#{multiplier}",
      source: "bench_product_grid scaled x#{multiplier}",
      template: spec.template,
      assigns: scaled_product_grid_assigns(spec.assigns, multiplier),
      expected: nil
    }
  end

  defp build_empty_scaled_product_grid_case!(multiplier) do
    spec = load_spec!("bench_product_grid")

    %{
      kind: :synthetic,
      name: "empty_product_grid_assigns_x#{multiplier}",
      source: "bench_product_grid assigns scaled x#{multiplier}",
      template: "",
      assigns: scaled_product_grid_assigns(spec.assigns, multiplier),
      expected: nil
    }
  end

  defp build_grid_variant_case!(name) do
    assigns = scaled_product_grid_assigns(load_spec!("bench_product_grid").assigns, 100)

    template =
      case name do
        "grid_static_x100" ->
          "{% for product in products %}<div>{% for variant in product.variants %}<span></span>{% endfor %}</div>{% endfor %}"

        "grid_lookup_x100" ->
          "{% for product in products %}<div>{{ product.title }}{% for variant in product.variants %}<span>{{ variant.sku }}</span>{% endfor %}</div>{% endfor %}"

        "grid_filters_x100" ->
          "{% for product in products %}<div class=\"{% if forloop.first %}featured{% endif %}{% cycle ' odd', ' even' %}\"><h3>{{ product.title | escape }}</h3><p>{{ product.description | truncate: 80 }}</p>{% if product.compare_at_price > product.price %}<span>{{ product.compare_at_price | minus: product.price }}</span>{% endif %}{% for variant in product.variants %}<button class=\"{% if variant.available %}a{% else %}s{% endif %}\">{{ variant.sku | downcase | replace: ' ', '-' }}</button>{% endfor %}{% for tag in product.tags limit:3 %}<em>{{ tag | downcase | replace: ' ', '-' }}</em>{% endfor %}</div>{% endfor %}"
      end

    %{
      kind: :synthetic,
      name: name,
      source: "bench_product_grid variant x100",
      template: template,
      assigns: assigns,
      expected: nil
    }
  end

  defp scaled_product_grid_assigns(assigns, multiplier) do
    products = assigns["products"] || []

    scaled_products =
      for copy_index <- 1..multiplier,
          {product, product_index} <- Enum.with_index(products, 1) do
        suffix = " #{copy_index}-#{product_index}"

        variants =
          Enum.map(product["variants"] || [], fn variant ->
            Map.update(variant, "sku", "", &(&1 <> "-#{copy_index}-#{product_index}"))
          end)

        product
        |> Map.update("title", suffix, &(&1 <> suffix))
        |> Map.put("variants", variants)
      end

    assigns
    |> Map.put("products", scaled_products)
    |> Map.put("total_pages", max(assigns["total_pages"] || 1, multiplier))
  end

  defp verify_case!(bench_case) do
    {:ok, liquidrs_ref} = LiquidRs.compile(bench_case.template)
    {:ok, liquidrs_output} = LiquidRs.render(liquidrs_ref, bench_case.assigns)

    solid_template = Solid.parse!(bench_case.template)
    solid_output = solid_template |> Solid.render!(bench_case.assigns) |> IO.iodata_to_binary()

    if liquidrs_output != solid_output do
      raise "#{bench_case.name}: LiquidRs and Solid produced different output"
    end

    if bench_case.expected && liquidrs_output != bench_case.expected do
      raise "#{bench_case.name}: engine output did not match liquid-spec expected output"
    end

    Map.merge(bench_case, %{
      liquidrs_ref: liquidrs_ref,
      solid_template: solid_template
    })
  end

  defp print_case_overview(cases) do
    IO.puts("Benchmarking LiquidRs vs Solid")
    IO.puts("")

    Enum.each(cases, fn bench_case ->
      IO.puts([
        "- ",
        bench_case.name,
        " | source=",
        bench_case.source,
        " | template_bytes=",
        Integer.to_string(byte_size(bench_case.template)),
        " | assigns_bytes=",
        Integer.to_string(assigns_size(bench_case.assigns))
      ])
    end)

    IO.puts("")
  end

  defp assigns_size(assigns) do
    assigns |> Jason.encode!() |> byte_size()
  end

  defp load_spec!(spec_name) do
    benchmark_dir = Path.expand("../specs_json/benchmarks", __DIR__)

    benchmark_dir
    |> Path.join("*.json")
    |> Path.wildcard()
    |> Enum.reject(&String.ends_with?(&1, "suite.json"))
    |> Enum.find_value(fn path ->
      path
      |> File.read!()
      |> Jason.decode!()
      |> Map.get("specs", [])
      |> Enum.find_value(fn spec ->
        if spec["name"] == spec_name do
          %{
            name: spec_name,
            source: Path.relative_to(path, File.cwd!()),
            template: spec["template"] || "",
            assigns: normalize(spec["environment"] || %{}),
            expected: spec["expected"]
          }
        end
      end)
    end)
    |> case do
      nil -> raise "Benchmark spec not found: #{spec_name}"
      spec -> spec
    end
  end

  defp normalize(map) when is_map(map) do
    map
    |> Map.delete("__keys__")
    |> Enum.map(fn {key, value} -> {key, normalize(value)} end)
    |> Map.new()
  end

  defp normalize(list) when is_list(list), do: Enum.map(list, &normalize/1)
  defp normalize(value), do: value
end

BenchSolid.run(System.argv())
