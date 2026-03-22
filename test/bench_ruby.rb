#!/usr/bin/env ruby
require "liquid"
require "benchmark"

templates = [
  ["plain text", "Hello, World!", {}],
  ["variable", "Hello, {{ name }}!", {"name" => "World"}],
  ["filter chain", "{{ name | upcase | prepend: 'Hi ' | append: '!' }}", {"name" => "world"}],
  ["if/else", "{% if show %}yes{% else %}no{% endif %}", {"show" => true}],
  ["for loop (10)", "{% for i in (1..10) %}{{ i }}{% endfor %}", {}],
  ["for loop (100)", "{% for i in (1..100) %}{{ i }}{% endfor %}", {}],
  ["nested for (10x10)", "{% for i in (1..10) %}{% for j in (1..10) %}{{ i }}.{{ j }} {% endfor %}{% endfor %}", {}],
  ["assign + capture", "{% assign x = 'hello' %}{% capture y %}{{ x | upcase }}{% endcapture %}{{ y }}", {}],
  ["complex filters", "{{ items | sort | reverse | first }}", {"items" => (1..100).to_a}],
  ["10 assigns", (1..10).map { |i| "{% assign v#{i} = #{i} %}" }.join + "{{ v10 }}", {}],
]

puts "Ruby Liquid Benchmark (#{Liquid::VERSION})\n\n"
puts "#{"Template".ljust(30)}#{"Compile+Render".rjust(16)}#{"Render only".rjust(16)}#{"Ops/s".rjust(10)}"
puts "-" * 72

templates.each do |name, source, env|
  iterations = 10_000

  # Compile+render
  start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  iterations.times { Liquid::Template.parse(source).render(env) }
  total_s = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
  total_avg = total_s / iterations * 1_000_000

  # Render only (pre-compiled)
  compiled = Liquid::Template.parse(source)
  start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
  iterations.times { compiled.render(env) }
  render_s = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
  render_avg = render_s / iterations * 1_000_000

  ops = (1_000_000 / total_avg).to_i

  puts "#{name.ljust(30)}#{("%.1fµs" % total_avg).rjust(16)}#{("%.1fµs" % render_avg).rjust(16)}#{ops.to_s.rjust(10)}"
end
