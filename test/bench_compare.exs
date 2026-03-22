defmodule BenchCompare do
  @iterations 10_000

  @templates [
    {"plain text", "Hello, World!", %{}},
    {"variable", "Hello, {{ name }}!", %{"name" => "World"}},
    {"filter chain", "{{ name | upcase | prepend: 'Hi ' | append: '!' }}", %{"name" => "world"}},
    {"if/else", "{% if show %}yes{% else %}no{% endif %}", %{"show" => true}},
    {"for loop (10)", "{% for i in (1..10) %}{{ i }}{% endfor %}", %{}},
    {"for loop (100)", "{% for i in (1..100) %}{{ i }}{% endfor %}", %{}},
    {"nested for (10x10)",
     "{% for i in (1..10) %}{% for j in (1..10) %}{{ i }}.{{ j }} {% endfor %}{% endfor %}", %{}},
    {"assign + capture",
     "{% assign x = 'hello' %}{% capture y %}{{ x | upcase }}{% endcapture %}{{ y }}", %{}},
    {"complex filters", "{{ items | sort | reverse | first }}",
     %{"items" => Enum.to_list(1..100)}},
    {"10 assigns",
     Enum.map(1..10, &"{% assign v#{&1} = #{&1} %}") |> Enum.join() |> Kernel.<>("{{ v10 }}"),
     %{}}
  ]

  def run do
    solid_version = Application.spec(:solid, :vsn) |> to_string()

    IO.puts("=== Liquid Engine Comparison ===\n")
    IO.puts("LiquidRs (Rust NIF) vs Solid #{solid_version} (pure Elixir)\n")
    IO.puts("Render-only µs (pre-compiled template, #{@iterations} iterations)\n")

    header =
      String.pad_trailing("Template", 28) <>
        String.pad_leading("LiquidRs", 12) <>
        String.pad_leading("Solid", 12) <>
        String.pad_leading("Speedup", 10)

    IO.puts(header)
    IO.puts(String.duplicate("-", 62))

    results =
      for {name, template, env} <- @templates do
        liquidrs_us = bench_liquidrs(template, env)
        solid_us = bench_solid(template, env)
        speedup = Float.round(solid_us / max(liquidrs_us, 0.1), 1)

        IO.puts(
          String.pad_trailing(name, 28) <>
            String.pad_leading("#{Float.round(liquidrs_us, 1)}µs", 12) <>
            String.pad_leading("#{Float.round(solid_us, 1)}µs", 12) <>
            String.pad_leading("#{speedup}x", 10)
        )

        {name, liquidrs_us, solid_us, speedup}
      end

    IO.puts("")

    avg_speedup =
      results
      |> Enum.map(fn {_, _, _, s} -> s end)
      |> Enum.sum()
      |> Kernel./(length(results))
      |> Float.round(1)

    positive_speedups = Enum.filter(results, fn {_, _, _, s} -> s > 0.0 end)

    geomean_speedup =
      if length(positive_speedups) > 0 do
        positive_speedups
        |> Enum.map(fn {_, _, _, s} -> :math.log(s) end)
        |> Enum.sum()
        |> Kernel./(length(positive_speedups))
        |> :math.exp()
        |> Float.round(1)
      else
        0.0
      end

    IO.puts("Average speedup:      #{avg_speedup}x")

    IO.puts(
      "Geometric mean:       #{geomean_speedup}x (#{length(positive_speedups)} of #{length(results)} templates where LiquidRs was faster)"
    )

    IO.puts("\n=== Compile + Render (µs) ===\n")

    header2 =
      String.pad_trailing("Template", 28) <>
        String.pad_leading("LiquidRs", 12) <>
        String.pad_leading("Solid", 12) <>
        String.pad_leading("Speedup", 10)

    IO.puts(header2)
    IO.puts(String.duplicate("-", 62))

    total_results =
      for {name, template, env} <- @templates do
        liquidrs_us = bench_liquidrs_total(template, env)
        solid_us = bench_solid_total(template, env)
        speedup = Float.round(solid_us / max(liquidrs_us, 0.1), 1)

        IO.puts(
          String.pad_trailing(name, 28) <>
            String.pad_leading("#{Float.round(liquidrs_us, 1)}µs", 12) <>
            String.pad_leading("#{Float.round(solid_us, 1)}µs", 12) <>
            String.pad_leading("#{speedup}x", 10)
        )

        {name, liquidrs_us, solid_us, speedup}
      end

    IO.puts("")

    avg_speedup2 =
      total_results
      |> Enum.map(fn {_, _, _, s} -> s end)
      |> Enum.sum()
      |> Kernel./(length(total_results))
      |> Float.round(1)

    positive_speedups2 = Enum.filter(total_results, fn {_, _, _, s} -> s > 0.0 end)

    geomean_speedup2 =
      if length(positive_speedups2) > 0 do
        positive_speedups2
        |> Enum.map(fn {_, _, _, s} -> :math.log(s) end)
        |> Enum.sum()
        |> Kernel./(length(positive_speedups2))
        |> :math.exp()
        |> Float.round(1)
      else
        0.0
      end

    IO.puts("Average speedup:      #{avg_speedup2}x")

    IO.puts(
      "Geometric mean:       #{geomean_speedup2}x (#{length(positive_speedups2)} of #{length(total_results)} templates where LiquidRs was faster)"
    )
  end

  defp bench_liquidrs(template, env) do
    {:ok, ref} = LiquidRs.compile(template)
    # Warmup
    for _ <- 1..100, do: LiquidRs.render(ref, env)

    {us, _} = :timer.tc(fn -> for _ <- 1..@iterations, do: LiquidRs.render(ref, env) end)
    us / @iterations
  end

  defp bench_liquidrs_total(template, env) do
    # Warmup
    for _ <- 1..100, do: LiquidRs.compile_and_render(template, env)

    {us, _} =
      :timer.tc(fn -> for _ <- 1..@iterations, do: LiquidRs.compile_and_render(template, env) end)

    us / @iterations
  end

  defp bench_solid(template, env) do
    {:ok, parsed} = Solid.parse(template)
    # Warmup
    for _ <- 1..100, do: Solid.render!(parsed, env)

    {us, _} = :timer.tc(fn -> for _ <- 1..@iterations, do: Solid.render!(parsed, env) end)
    us / @iterations
  end

  defp bench_solid_total(template, env) do
    # Warmup
    for _ <- 1..100 do
      {:ok, parsed} = Solid.parse(template)
      Solid.render!(parsed, env)
    end

    {us, _} =
      :timer.tc(fn ->
        for _ <- 1..@iterations do
          {:ok, parsed} = Solid.parse(template)
          Solid.render!(parsed, env)
        end
      end)

    us / @iterations
  end
end

BenchCompare.run()
