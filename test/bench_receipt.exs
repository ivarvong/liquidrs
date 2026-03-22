defmodule BenchReceipt do
  @iterations 1000

  def run do
    template = File.read!(Path.expand("bench_receipt/receipt.liquid", __DIR__))

    assigns =
      Path.expand("bench_receipt/assigns.json", __DIR__)
      |> File.read!()
      |> Jason.decode!()

    {:ok, liquidrs_ref} = LiquidRs.compile(template)
    liquidrs_output = normalize_output(render_liquidrs!(liquidrs_ref, assigns))

    solid_template = Solid.parse!(template)
    solid_output = normalize_output(render_solid!(solid_template, assigns))

    if liquidrs_output != solid_output do
      raise "LiquidRs and Solid receipt output differed"
    end

    ruby = ruby_result!()
    compare_ruby_output!(liquidrs_output, ruby)

    liquidrs_compile_render = avg_us(fn -> LiquidRs.compile_and_render(template, assigns) end)
    liquidrs_render = avg_us(fn -> LiquidRs.render(liquidrs_ref, assigns) end)
    solid_parse_render = avg_us(fn -> Solid.parse!(template) |> Solid.render!(assigns) end)
    solid_render = avg_us(fn -> Solid.render!(solid_template, assigns) end)

    rows = [
      {"LiquidRs", liquidrs_compile_render, liquidrs_render},
      {"Solid", solid_parse_render, solid_render},
      {"Ruby Liquid #{ruby["version"]}", ruby["compile_render_us"], ruby["render_us"]}
    ]

    IO.puts("Ecommerce Receipt Benchmark\n")
    IO.puts("Template: test/bench_receipt/receipt.liquid")
    IO.puts("Data: test/bench_receipt/assigns.json")
    IO.puts("Iterations per measurement: #{@iterations}\n")

    header =
      String.pad_trailing("Engine", 22) <>
        String.pad_leading("Compile+Render", 18) <>
        String.pad_leading("Render Only", 16) <>
        String.pad_leading("Render Ops/s", 15)

    IO.puts(header)
    IO.puts(String.duplicate("-", 71))

    Enum.each(rows, fn {name, compile_render_us, render_us} ->
      ops = trunc(1_000_000 / max(render_us, 0.1))

      IO.puts(
        String.pad_trailing(name, 22) <>
          String.pad_leading(format_us(compile_render_us), 18) <>
          String.pad_leading(format_us(render_us), 16) <>
          String.pad_leading(Integer.to_string(ops), 15)
      )
    end)
  end

  defp render_liquidrs!(ref, assigns) do
    case LiquidRs.render(ref, assigns) do
      {:ok, output} -> output
      {:error, reason} -> raise "LiquidRs render failed: #{reason}"
    end
  end

  defp render_solid!(template, assigns) do
    template
    |> Solid.render!(assigns)
    |> IO.iodata_to_binary()
  end

  defp ruby_result! do
    {json, 0} =
      System.cmd("ruby", [Path.expand("bench_receipt_ruby.rb", __DIR__)],
        env: [{"RECEIPT_BENCH_ITERATIONS", Integer.to_string(@iterations)}]
      )

    Jason.decode!(json)
  end

  defp compare_ruby_output!(output, ruby) do
    expected = :crypto.hash(:sha256, output) |> Base.encode16(case: :lower)

    if ruby["output_sha256"] != expected do
      raise "Ruby Liquid receipt output differed"
    end
  end

  defp avg_us(fun) do
    {us, _} = :timer.tc(fn -> for _ <- 1..@iterations, do: fun.() end)
    us / @iterations
  end

  defp normalize_output(output), do: String.trim_leading(output)

  defp format_us(us) when us >= 1000, do: "#{Float.round(us / 1000, 2)} ms"
  defp format_us(us), do: "#{Float.round(us, 1)} us"
end

BenchReceipt.run()
