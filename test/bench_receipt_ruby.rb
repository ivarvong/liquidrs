#!/usr/bin/env ruby
require "benchmark"
require "digest"
require "json"
require "liquid"

base = File.expand_path("bench_receipt", __dir__)
template = File.read(File.join(base, "receipt.liquid"))
assigns = JSON.parse(File.read(File.join(base, "assigns.json")))
iterations = Integer(ENV.fetch("RECEIPT_BENCH_ITERATIONS", "1000"))

compiled = Liquid::Template.parse(template)
rendered = compiled.render!(assigns).sub(/\A\s+/, "")

compile_render_s = Benchmark.realtime do
  iterations.times { Liquid::Template.parse(template).render!(assigns) }
end

render_s = Benchmark.realtime do
  iterations.times { compiled.render!(assigns) }
end

result = {
  engine: "ruby_liquid",
  version: Liquid::VERSION,
  iterations: iterations,
  compile_render_us: (compile_render_s / iterations * 1_000_000.0),
  render_us: (render_s / iterations * 1_000_000.0),
  output_sha256: Digest::SHA256.hexdigest(rendered)
}

puts JSON.generate(result)
