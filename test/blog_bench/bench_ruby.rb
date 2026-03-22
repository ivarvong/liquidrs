#!/usr/bin/env ruby
require "liquid"
require "benchmark"

TEMPLATE_DIR = File.join(__dir__, "templates")
ITERATIONS   = 2_000

# ── FileSystem ──────────────────────────────────────────────────────────────
class MemFileSystem
  def initialize(templates)
    @templates = templates
  end

  def read_template_file(template_path)
    key = File.basename(template_path)
    @templates[key] || @templates["_#{key}"] || @templates[key.delete_prefix("_")] ||
      raise(Liquid::FileSystemError, "Template not found: #{template_path}")
  end
end

# ── Load templates ──────────────────────────────────────────────────────────
templates = {}
Dir.glob(File.join(TEMPLATE_DIR, "*.liquid")).each do |path|
  name = File.basename(path, ".liquid")
  templates[name] = File.read(path)
end

puts "Templates: #{templates.size}"

# ── Data ────────────────────────────────────────────────────────────────────
authors = [
  {"name"=>"Alice Chen","slug"=>"alice-chen","avatar"=>"https://i.pravatar.cc/64?u=alice"},
  {"name"=>"Bob Kimura","slug"=>"bob-kimura","avatar"=>"https://i.pravatar.cc/64?u=bob"},
  {"name"=>"Carol Davis","slug"=>"carol-davis","avatar"=>"https://i.pravatar.cc/64?u=carol"},
  {"name"=>"Dan Park","slug"=>"dan-park","avatar"=>"https://i.pravatar.cc/64?u=dan"},
]
tag_defs = [
  {"name"=>"Elixir","slug"=>"elixir","post_count"=>42},
  {"name"=>"Rust","slug"=>"rust","post_count"=>38},
  {"name"=>"Performance","slug"=>"performance","post_count"=>31},
  {"name"=>"Web Dev","slug"=>"web-dev","post_count"=>55},
  {"name"=>"Databases","slug"=>"databases","post_count"=>27},
  {"name"=>"DevOps","slug"=>"devops","post_count"=>19},
  {"name"=>"Open Source","slug"=>"open-source","post_count"=>44},
  {"name"=>"Tutorial","slug"=>"tutorial","post_count"=>61},
  {"name"=>"Opinion","slug"=>"opinion","post_count"=>23},
  {"name"=>"Case Study","slug"=>"case-study","post_count"=>15},
  {"name"=>"Architecture","slug"=>"architecture","post_count"=>29},
  {"name"=>"Security","slug"=>"security","post_count"=>18},
]
posts = (1..12).map do |i|
  author = authors[(i - 1) % authors.size]
  post_tags = tag_defs[i % 5, 2]
  {"id"=>i,"title"=>"Post #{i}: Exploring Topic #{i}","url"=>"/posts/post-#{i}",
   "excerpt"=>"This is a detailed exploration of the topic. We cover fundamentals, advanced patterns, and real-world applications in a comprehensive manner.",
   "cover_image"=>"https://picsum.photos/seed/post#{i}/800/450",
   "author"=>author,"tags"=>post_tags,
   "published_at"=>"2024-0#{(i % 9) + 1}-#{((i * 3) % 28 + 1).to_s.rjust(2,'0')}",
   "reading_time"=>(i * 7) % 15 + 3,"comment_count"=>(i * 11) % 40,
   "view_count"=>(i * 1337) + 5000,"sponsored"=>(i % 7 == 0)}
end

data = {
  "blog" => {"name"=>"The Dev Dispatch","tagline"=>"Engineering depth, delivered weekly",
    "description"=>"Deep technical writing for software engineers who care about craft.",
    "post_count"=>247,"author_count"=>authors.size,"subscriber_count"=>18_400},
  "site" => {
    "name"=>"The Dev Dispatch","logo"=>"/assets/logo.svg","asset_version"=>"3a9f2c1",
    "nav_items" => [
      {"label"=>"Home","url"=>"/","new_tab"=>false,"children"=>[]},
      {"label"=>"Topics","url"=>"/topics","new_tab"=>false,"children"=>[
        {"label"=>"Elixir","url"=>"/tag/elixir"},{"label"=>"Rust","url"=>"/tag/rust"},
      ]},
      {"label"=>"Authors","url"=>"/authors","new_tab"=>false,"children"=>[]},
      {"label"=>"GitHub","url"=>"https://github.com","new_tab"=>true,"children"=>[]},
    ],
    "footer_sections" => [
      {"title"=>"Content","links"=>[{"label"=>"All Posts","url"=>"/posts"},{"label"=>"Topics","url"=>"/topics"}]},
      {"title"=>"Company","links"=>[{"label"=>"About","url"=>"/about"},{"label"=>"Privacy","url"=>"/privacy"}]},
    ],
    "social_accounts" => [
      {"platform"=>"twitter","url"=>"https://twitter.com/devdispatch"},
      {"platform"=>"github","url"=>"https://github.com/devdispatch"},
    ],
  },
  "page" => {"url"=>"/","canonical_url"=>"https://devdispatch.io/","base_url"=>"/",
    "featured_post"=>posts.first,"current_tag"=>nil,"current_author"=>nil},
  "posts" => posts,
  "popular_posts" => posts.sort_by{|p| -p["view_count"]}.first(5),
  "all_tags" => tag_defs,
  "pagination" => {"current_page"=>1,"total_pages"=>8,"prev_page"=>nil,"next_page"=>2},
}

# ── Register filesystem ──────────────────────────────────────────────────────
fs = MemFileSystem.new(templates)
Liquid::Template.file_system = fs

main_src = templates["blog"]

# Verify
compiled = Liquid::Template.parse(main_src)
out = compiled.render(data)
puts "Output: #{out.bytesize} bytes\n\n"

puts "Benchmarking #{ITERATIONS} iterations...\n\n"

# Render only
start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
ITERATIONS.times { compiled.render(data) }
render_s = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
render_avg = render_s / ITERATIONS * 1_000_000

# Compile + render
start = Process.clock_gettime(Process::CLOCK_MONOTONIC)
ITERATIONS.times { Liquid::Template.parse(main_src).render(data) }
total_s = Process.clock_gettime(Process::CLOCK_MONOTONIC) - start
total_avg = total_s / ITERATIONS * 1_000_000

puts "=== Blog Page Benchmark (Ruby Liquid #{Liquid::VERSION}) ==="
puts "%-22s %12s %12s" % ["", "Ruby Liquid", ""]
puts "-" * 50
puts "%-22s %10.1fµs" % ["Render only", render_avg]
puts "%-22s %10.1fµs" % ["Compile + Render", total_avg]
puts "%-22s %10d" % ["Renders/sec", (1_000_000 / total_avg).to_i]
