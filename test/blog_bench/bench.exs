defmodule BlogBench do
  @template_dir Path.expand("templates", __DIR__)
  @iterations 2_000

  # ── Solid filesystem adapter backed by an in-memory map ────────────────────
  # Solid's LocalFileSystem uses pattern "_%s.liquid" by default, so it looks
  # up e.g. "_nav.liquid" for {% render 'nav' %}. We store templates under their
  # full filename key (e.g. "_nav") and do the same lookup here.
  defmodule MemFileSystem do
    @behaviour Solid.FileSystem

    defstruct [:templates]

    def new(templates), do: %__MODULE__{templates: templates}

    @impl true
    def read_template_file(name, %__MODULE__{templates: templates}) do
      # Try exact name, then with leading underscore, then without
      candidates = [name, "_#{name}", String.trim_leading(name, "_")]
      result = Enum.find_value(candidates, fn k -> Map.get(templates, k) end)

      case result do
        nil -> {:error, %Solid.FileSystem.Error{reason: "Template not found: #{name}"}}
        src -> {:ok, src}
      end
    end
  end

  # ── Realistic blog data ─────────────────────────────────────────────────────
  def build_data do
    authors = [
      %{
        "name" => "Alice Chen",
        "slug" => "alice-chen",
        "avatar" => "https://i.pravatar.cc/64?u=alice"
      },
      %{
        "name" => "Bob Kimura",
        "slug" => "bob-kimura",
        "avatar" => "https://i.pravatar.cc/64?u=bob"
      },
      %{
        "name" => "Carol Davis",
        "slug" => "carol-davis",
        "avatar" => "https://i.pravatar.cc/64?u=carol"
      },
      %{"name" => "Dan Park", "slug" => "dan-park", "avatar" => "https://i.pravatar.cc/64?u=dan"}
    ]

    tag_defs = [
      %{"name" => "Elixir", "slug" => "elixir", "post_count" => 42},
      %{"name" => "Rust", "slug" => "rust", "post_count" => 38},
      %{"name" => "Performance", "slug" => "performance", "post_count" => 31},
      %{"name" => "Web Dev", "slug" => "web-dev", "post_count" => 55},
      %{"name" => "Databases", "slug" => "databases", "post_count" => 27},
      %{"name" => "DevOps", "slug" => "devops", "post_count" => 19},
      %{"name" => "Open Source", "slug" => "open-source", "post_count" => 44},
      %{"name" => "Tutorial", "slug" => "tutorial", "post_count" => 61},
      %{"name" => "Opinion", "slug" => "opinion", "post_count" => 23},
      %{"name" => "Case Study", "slug" => "case-study", "post_count" => 15},
      %{"name" => "Architecture", "slug" => "architecture", "post_count" => 29},
      %{"name" => "Security", "slug" => "security", "post_count" => 18}
    ]

    posts =
      for i <- 1..12 do
        author = Enum.at(authors, rem(i - 1, length(authors)))
        post_tags = Enum.slice(tag_defs, rem(i, 5), 2)

        %{
          "id" => i,
          "title" =>
            "Post #{i}: #{Enum.at(["Deep Dive into", "Understanding", "Building", "Mastering", "Exploring"], rem(i, 5))} #{Enum.at(["Elixir NIFs", "Rust Performance", "Distributed Systems", "Template Engines", "WebAssembly"], rem(i, 5))}",
          "url" => "/posts/post-#{i}",
          "excerpt" =>
            "This is a detailed exploration of the topic. We cover fundamentals, advanced patterns, and real-world applications in a comprehensive manner that will benefit developers at all skill levels.",
          "cover_image" => "https://picsum.photos/seed/post#{i}/800/450",
          "author" => author,
          "tags" => post_tags,
          "published_at" =>
            "2024-0#{rem(i, 9) + 1}-#{String.pad_leading(to_string(rem(i * 3, 28) + 1), 2, "0")}",
          "reading_time" => rem(i * 7, 15) + 3,
          "comment_count" => rem(i * 11, 40),
          "view_count" => i * 1337 + 5000,
          "sponsored" => rem(i, 7) == 0
        }
      end

    popular_posts = Enum.sort_by(posts, & &1["view_count"], :desc) |> Enum.take(5)

    %{
      "blog" => %{
        "name" => "The Dev Dispatch",
        "tagline" => "Engineering depth, delivered weekly",
        "description" => "Deep technical writing for software engineers who care about craft.",
        "post_count" => 247,
        "author_count" => length(authors),
        "subscriber_count" => 18_400
      },
      "site" => %{
        "name" => "The Dev Dispatch",
        "logo" => "/assets/logo.svg",
        "asset_version" => "3a9f2c1",
        "nav_items" => [
          %{"label" => "Home", "url" => "/", "new_tab" => false, "children" => []},
          %{
            "label" => "Topics",
            "url" => "/topics",
            "new_tab" => false,
            "children" => [
              %{"label" => "Elixir", "url" => "/tag/elixir"},
              %{"label" => "Rust", "url" => "/tag/rust"},
              %{"label" => "Web Dev", "url" => "/tag/web-dev"}
            ]
          },
          %{"label" => "Authors", "url" => "/authors", "new_tab" => false, "children" => []},
          %{"label" => "Podcast", "url" => "/podcast", "new_tab" => false, "children" => []},
          %{
            "label" => "GitHub",
            "url" => "https://github.com",
            "new_tab" => true,
            "children" => []
          }
        ],
        "footer_sections" => [
          %{
            "title" => "Content",
            "links" => [
              %{"label" => "All Posts", "url" => "/posts"},
              %{"label" => "Topics", "url" => "/topics"},
              %{"label" => "Authors", "url" => "/authors"},
              %{"label" => "Archive", "url" => "/archive"}
            ]
          },
          %{
            "title" => "Company",
            "links" => [
              %{"label" => "About", "url" => "/about"},
              %{"label" => "Advertise", "url" => "/advertise"},
              %{"label" => "Privacy", "url" => "/privacy"},
              %{"label" => "Terms", "url" => "/terms"}
            ]
          },
          %{
            "title" => "Community",
            "links" => [
              %{"label" => "Newsletter", "url" => "/subscribe"},
              %{"label" => "Slack", "url" => "/slack"},
              %{"label" => "RSS", "url" => "/feed.xml"}
            ]
          }
        ],
        "social_accounts" => [
          %{"platform" => "twitter", "url" => "https://twitter.com/devdispatch"},
          %{"platform" => "github", "url" => "https://github.com/devdispatch"},
          %{"platform" => "linkedin", "url" => "https://linkedin.com/company/devdispatch"},
          %{"platform" => "youtube", "url" => "https://youtube.com/@devdispatch"}
        ]
      },
      "page" => %{
        "url" => "/",
        "canonical_url" => "https://devdispatch.io/",
        "base_url" => "/",
        "featured_post" => hd(posts),
        "current_tag" => nil,
        "current_author" => nil
      },
      "posts" => posts,
      "popular_posts" => popular_posts,
      "all_tags" => tag_defs,
      "pagination" => %{
        "current_page" => 1,
        "total_pages" => 8,
        "prev_page" => nil,
        "next_page" => 2
      }
    }
  end

  # ── Load templates ──────────────────────────────────────────────────────────
  def load_templates do
    Path.wildcard(Path.join(@template_dir, "*.liquid"))
    |> Map.new(fn path ->
      name = Path.basename(path, ".liquid")
      {name, File.read!(path)}
    end)
  end

  # ── LiquidRs filesystem map (strip leading underscore for partial names) ──
  def liquidrs_filesystem(templates) do
    Map.new(templates, fn {name, src} ->
      # LiquidRs render tag looks up "nav", "footer" etc. (no underscore)
      key = String.trim_leading(name, "_")
      {key, src}
    end)
  end

  def run do
    IO.puts("Loading templates and building data...")
    templates = load_templates()
    data = build_data()
    main_src = templates["blog"]
    fs_map = liquidrs_filesystem(templates)

    IO.puts(
      "Templates: #{map_size(templates)}, Posts: #{length(data["posts"])}, Tags: #{length(data["all_tags"])}\n"
    )

    # ── Verify all three engines produce output ──────────────────────────────
    IO.puts("Verifying engines...")

    {:ok, lr_ref} = LiquidRs.compile(main_src)
    {:ok, lr_out} = LiquidRs.render_with_filesystem(lr_ref, data, fs_map)
    IO.puts("  LiquidRs: #{byte_size(lr_out)} bytes output")

    solid_fs = {MemFileSystem, MemFileSystem.new(templates)}
    {:ok, solid_tpl} = Solid.parse(main_src)
    {:ok, solid_out, _} = Solid.render(solid_tpl, data, file_system: solid_fs)
    solid_bytes = solid_out |> IO.iodata_to_binary() |> byte_size()
    IO.puts("  Solid:    #{solid_bytes} bytes output")

    IO.puts("")

    # ── Benchmark ────────────────────────────────────────────────────────────
    IO.puts("Benchmarking (#{@iterations} iterations each)...\n")

    # LiquidRs render-only (pre-compiled)
    {lr_render_us, _} =
      :timer.tc(fn ->
        for _ <- 1..@iterations do
          LiquidRs.render_with_filesystem(lr_ref, data, fs_map)
        end
      end)

    # LiquidRs compile + render
    {lr_total_us, _} =
      :timer.tc(fn ->
        for _ <- 1..@iterations do
          {:ok, ref} = LiquidRs.compile(main_src)
          LiquidRs.render_with_filesystem(ref, data, fs_map)
        end
      end)

    # Solid render-only (pre-parsed)
    {solid_render_us, _} =
      :timer.tc(fn ->
        for _ <- 1..@iterations do
          Solid.render!(solid_tpl, data, file_system: solid_fs)
        end
      end)

    # Solid parse + render
    {solid_total_us, _} =
      :timer.tc(fn ->
        for _ <- 1..@iterations do
          {:ok, tpl} = Solid.parse(main_src)
          Solid.render!(tpl, data, file_system: solid_fs)
        end
      end)

    lr_render_avg = lr_render_us / @iterations
    lr_total_avg = lr_total_us / @iterations
    solid_render_avg = solid_render_us / @iterations
    solid_total_avg = solid_total_us / @iterations

    render_speedup = Float.round(solid_render_avg / lr_render_avg, 1)
    total_speedup = Float.round(solid_total_avg / lr_total_avg, 1)

    col = fn s, w -> String.pad_leading(s, w) end
    lbl = fn s -> String.pad_trailing(s, 22) end

    IO.puts("=== Blog Page Benchmark ===")
    IO.puts("Output size: #{byte_size(lr_out)} bytes (~#{div(byte_size(lr_out), 1024)}KB)\n")
    IO.puts(lbl.("") <> col.("LiquidRs", 14) <> col.("Solid", 14) <> col.("Speedup", 12))
    IO.puts(String.duplicate("-", 62))

    IO.puts(
      lbl.("Render only") <>
        col.("#{Float.round(lr_render_avg, 1)}µs", 14) <>
        col.("#{Float.round(solid_render_avg, 1)}µs", 14) <>
        col.("#{render_speedup}x", 12)
    )

    IO.puts(
      lbl.("Compile + Render") <>
        col.("#{Float.round(lr_total_avg, 1)}µs", 14) <>
        col.("#{Float.round(solid_total_avg, 1)}µs", 14) <>
        col.("#{total_speedup}x", 12)
    )

    IO.puts(
      lbl.("Renders/sec") <>
        col.("#{trunc(1_000_000 / lr_total_avg)}", 14) <>
        col.("#{trunc(1_000_000 / solid_total_avg)}", 14) <>
        ""
    )
  end
end

BlogBench.run()
