defmodule Bench do
  def run do
    specs = load_specs()
    IO.puts("LiquidRs Benchmark — #{length(specs)} templates\n")

    header =
      String.pad_trailing("Template", 45) <>
        String.pad_leading("Compile", 12) <>
        String.pad_leading("Render", 12) <>
        String.pad_leading("Total", 12) <>
        String.pad_leading("Ops/s", 10)

    IO.puts(header)
    IO.puts(String.duplicate("-", 91))

    Enum.each(specs, &bench_spec/1)

    IO.puts("")
    throughput_test()
  end

  defp bench_spec(spec) do
    name = String.slice(spec["name"] || "?", 0..43)
    template = spec["template"] || ""
    env = spec["environment"] || %{}
    fs = spec["filesystem"] || %{}

    case LiquidRs.compile(template) do
      {:ok, ref} ->
        render_result =
          if map_size(fs) > 0,
            do: LiquidRs.render_with_filesystem(ref, env, fs),
            else: LiquidRs.render(ref, env)

        case render_result do
          {:ok, _} -> bench_spec_ok(name, template, env, fs, ref)
          _ -> IO.puts(String.pad_trailing(name, 45) <> "  SKIP (render error)")
        end

      _ ->
        IO.puts(String.pad_trailing(name, 45) <> "  SKIP (compile error)")
    end
  end

  defp bench_spec_ok(name, template, env, fs, ref) do
    iterations = 1000

    {compile_us, _} =
      :timer.tc(fn -> for _ <- 1..iterations, do: LiquidRs.compile(template) end)

    {render_us, _} =
      :timer.tc(fn ->
        for _ <- 1..iterations do
          if map_size(fs) > 0,
            do: LiquidRs.render_with_filesystem(ref, env, fs),
            else: LiquidRs.render(ref, env)
        end
      end)

    {total_us, _} =
      :timer.tc(fn ->
        for _ <- 1..iterations, do: LiquidRs.compile_and_render(template, env)
      end)

    compile_avg = compile_us / iterations
    render_avg = render_us / iterations
    total_avg = total_us / iterations
    ops = trunc(1_000_000 / max(total_avg, 0.1))

    IO.puts(
      String.pad_trailing(name, 45) <>
        String.pad_leading("#{Float.round(compile_avg, 1)}µs", 12) <>
        String.pad_leading("#{Float.round(render_avg, 1)}µs", 12) <>
        String.pad_leading("#{Float.round(total_avg, 1)}µs", 12) <>
        String.pad_leading("#{ops}", 10)
    )
  end

  defp throughput_test do
    IO.puts("--- Throughput Test ---\n")

    templates = [
      {"plain text", "Hello, World!", %{}},
      {"variable", "Hello, {{ name }}!", %{"name" => "World"}},
      {"filter chain", "{{ name | upcase | prepend: 'Hi ' | append: '!' }}",
       %{"name" => "world"}},
      {"if/else", "{% if show %}yes{% else %}no{% endif %}", %{"show" => true}},
      {"for loop (10)", "{% for i in (1..10) %}{{ i }}{% endfor %}", %{}},
      {"for loop (100)", "{% for i in (1..100) %}{{ i }}{% endfor %}", %{}},
      {"nested for (10x10)",
       "{% for i in (1..10) %}{% for j in (1..10) %}{{ i }}.{{ j }} {% endfor %}{% endfor %}",
       %{}},
      {"assign + capture",
       "{% assign x = 'hello' %}{% capture y %}{{ x | upcase }}{% endcapture %}{{ y }}", %{}},
      {"complex filters", "{{ items | sort | reverse | first }}",
       %{"items" => Enum.to_list(1..100)}},
      {"10 assigns",
       Enum.map(1..10, &"{% assign v#{&1} = #{&1} %}") |> Enum.join() |> Kernel.<>("{{ v10 }}"),
       %{}}
    ]

    header =
      String.pad_trailing("Template", 30) <>
        String.pad_leading("Compile+Render", 16) <>
        String.pad_leading("Render only", 16) <>
        String.pad_leading("Ops/s", 10)

    IO.puts(header)
    IO.puts(String.duplicate("-", 72))

    for {name, template, env} <- templates do
      {:ok, ref} = LiquidRs.compile(template)
      iterations = 10_000

      {render_us, _} =
        :timer.tc(fn -> for _ <- 1..iterations, do: LiquidRs.render(ref, env) end)

      {total_us, _} =
        :timer.tc(fn -> for _ <- 1..iterations, do: LiquidRs.compile_and_render(template, env) end)

      render_avg = render_us / iterations
      total_avg = total_us / iterations
      ops = trunc(1_000_000 / max(total_avg, 0.1))

      IO.puts(
        String.pad_trailing(name, 30) <>
          String.pad_leading("#{Float.round(total_avg, 1)}µs", 16) <>
          String.pad_leading("#{Float.round(render_avg, 1)}µs", 16) <>
          String.pad_leading("#{ops}", 10)
      )
    end
  end

  defp load_specs do
    dir = Path.expand("../specs_json/benchmarks", __DIR__)

    Path.wildcard(Path.join(dir, "*.json"))
    |> Enum.reject(&String.ends_with?(&1, "suite.json"))
    |> Enum.flat_map(fn file ->
      data = Jason.decode!(File.read!(file))

      case data do
        %{"specs" => s} when is_list(s) -> s
        l when is_list(l) -> l
        _ -> []
      end
      |> Enum.filter(&(is_map(&1) and Map.has_key?(&1, "template")))
    end)
  end
end

Bench.run()
