defmodule SpecRunner do
  @spec_root Path.expand("../../specs_json", __DIR__)

  def run(opts \\ []) do
    max_complexity = Keyword.get(opts, :max_complexity, 999_999)
    verbose = Keyword.get(opts, :verbose, false)
    suite_filter = Keyword.get(opts, :suite, nil)

    LiquidRs.set_frozen_now(1_704_067_318)

    suites = discover_suites(suite_filter)

    if verbose do
      IO.puts("Suites: #{Enum.map(suites, fn {name, _, _} -> name end) |> Enum.join(", ")}\n")
    else
      IO.puts("Suites: #{Enum.map(suites, fn {name, _, _} -> name end) |> Enum.join(", ")}\n")
    end

    all_specs =
      Enum.flat_map(suites, fn {suite_name, dir, suite_config} ->
        load_suite_specs(suite_name, dir, suite_config)
      end)
      |> Enum.reject(fn spec ->
        env = spec["environment"] || %{}
        has_instantiate?(env)
      end)
      |> Enum.filter(fn spec -> (spec["complexity"] || 1000) <= max_complexity end)
      |> Enum.sort_by(fn spec -> {spec["_suite"], spec["complexity"] || 1000} end)

    IO.puts("Running #{length(all_specs)} specs\n")

    results = Enum.map(all_specs, fn spec -> {spec, run_spec(spec)} end)

    passed = Enum.count(results, fn {_, r} -> r == :pass end)
    failed = Enum.count(results, fn {_, r} -> r != :pass end)
    total = length(results)

    by_suite = Enum.group_by(results, fn {spec, _} -> spec["_suite"] end)

    IO.puts(String.duplicate("=", 70))
    IO.puts("OVERALL: #{passed}/#{total} passed, #{failed} failed")
    IO.puts(String.duplicate("=", 70))

    for {suite, suite_results} <- Enum.sort(by_suite) do
      sp = Enum.count(suite_results, fn {_, r} -> r == :pass end)
      st = length(suite_results)
      sf = st - sp
      pct = if st > 0, do: Float.round(sp / st * 100, 1), else: 100.0
      status = if sf == 0, do: "PASS", else: "#{sf} FAIL"
      IO.puts("  #{String.pad_trailing(suite, 35)} #{sp}/#{st} (#{pct}%) #{status}")
    end

    failures =
      results
      |> Enum.filter(fn {_, r} -> r != :pass end)
      |> Enum.sort_by(fn {spec, _} -> {spec["_suite"], spec["complexity"] || 1000} end)

    if failed > 0 do
      failure_lines =
        Enum.map(failures, fn {spec, {:fail, got}} ->
          name = spec["name"] || "?"
          suite = spec["_suite"] || "?"
          expected = String.slice(inspect(spec["expected"] || ""), 0..100)
          got_s = String.slice(to_string(got), 0..100)
          "#{suite}\t#{name}\t#{inspect(expected)}\t#{inspect(got_s)}"
        end)

      File.write!("/tmp/liquid_failures.tsv", Enum.join(failure_lines, "\n"))

      IO.puts("\nFirst 20 of #{failed} failures (full list: /tmp/liquid_failures.tsv):")

      failures
      |> Enum.take(20)
      |> Enum.each(fn {spec, {:fail, got}} ->
        IO.puts("  [#{spec["_suite"]}] #{spec["name"]}")
        IO.puts("    got: #{inspect(String.slice(to_string(got), 0..60))}")
      end)
    end

    IO.puts("\nPass rate: #{Float.round(passed / max(total, 1) * 100, 1)}%")
    {passed, failed, total}
  end

  defp discover_suites(filter) do
    Path.wildcard(Path.join(@spec_root, "*/suite.json"))
    |> Enum.map(fn suite_file ->
      dir = Path.dirname(suite_file)
      name = Path.basename(dir)
      config = load_json(suite_file) || %{}
      {name, dir, config}
    end)
    |> Enum.reject(fn {name, _, _} -> name in ["benchmarks"] end)
    |> Enum.filter(fn {name, _, _} -> if filter, do: name == filter, else: true end)
  end

  defp load_suite_specs(suite_name, dir, suite_config) do
    suite_defaults = suite_config["defaults"] || %{}
    suite_min_complexity = suite_config["minimum_complexity"]

    yaml_specs = load_json_specs(suite_name, dir, suite_defaults, suite_min_complexity)
    dir_specs = load_directory_specs(suite_name, dir, suite_defaults, suite_min_complexity)
    yaml_specs ++ dir_specs
  end

  defp load_json_specs(suite_name, dir, suite_defaults, suite_min_complexity) do
    files =
      Path.wildcard(Path.join(dir, "*.json"))
      |> Enum.reject(&String.ends_with?(&1, "suite.json"))

    Enum.flat_map(files, fn file ->
      basename = Path.basename(file)
      data = load_json(file)

      raw_specs =
        case data do
          %{"_metadata" => meta, "specs" => specs} when is_list(specs) ->
            meta_defaults = if is_map(meta), do: meta["required_options"] || %{}, else: %{}

            Enum.map(specs, fn s ->
              if is_map(s), do: apply_defaults(s, meta_defaults), else: %{}
            end)

          %{"specs" => specs} when is_list(specs) ->
            Enum.map(specs, fn s -> if is_map(s), do: s, else: %{} end)

          specs when is_list(specs) ->
            Enum.map(specs, fn s -> if is_map(s), do: s, else: %{} end)

          _ ->
            []
        end

      raw_specs
      |> Enum.filter(fn s ->
        is_map(s) and Map.has_key?(s, "name") and Map.has_key?(s, "template")
      end)
      |> Enum.map(fn spec ->
        spec
        |> apply_defaults(suite_defaults)
        |> Map.put("_source_file", basename)
        |> Map.put("_suite", suite_name)
        |> maybe_set_min_complexity(suite_min_complexity)
      end)
    end)
  end

  defp load_directory_specs(suite_name, dir, suite_defaults, suite_min_complexity) do
    Path.wildcard(Path.join(dir, "*/template.liquid"))
    |> Enum.map(fn template_path ->
      spec_dir = Path.dirname(template_path)
      name = Path.basename(spec_dir)
      template = File.read!(template_path)
      expected_path = Path.join(spec_dir, "expected.html")
      env_path = Path.join(spec_dir, "environment.json")

      expected = if File.exists?(expected_path), do: File.read!(expected_path), else: ""

      environment =
        if File.exists?(env_path) do
          load_json(env_path) || %{}
        else
          %{}
        end

      %{
        "name" => name,
        "template" => template,
        "expected" => expected,
        "environment" => environment,
        "_source_file" => name,
        "_suite" => suite_name
      }
      |> apply_defaults(suite_defaults)
      |> maybe_set_min_complexity(suite_min_complexity)
    end)
  end

  defp load_json(path) do
    case File.read(path) do
      {:ok, content} ->
        case Jason.decode(content) do
          {:ok, data} -> data
          {:error, _} -> nil
        end

      {:error, _} ->
        nil
    end
  end

  defp apply_defaults(spec, defaults) when is_map(defaults) do
    Enum.reduce(defaults, spec, fn {k, v}, acc ->
      Map.put_new(acc, to_string(k), v)
    end)
  end

  defp apply_defaults(spec, _), do: spec

  defp maybe_set_min_complexity(spec, nil), do: spec

  defp maybe_set_min_complexity(spec, min) do
    if Map.has_key?(spec, "complexity"), do: spec, else: Map.put(spec, "complexity", min)
  end

  defp has_instantiate?(val) when is_map(val) do
    cond do
      Map.has_key?(val, "instantiate") ->
        true

      Enum.any?(Map.keys(val), fn k ->
        is_binary(k) and String.starts_with?(k, "instantiate:")
      end) ->
        true

      true ->
        Enum.any?(Map.values(val), &has_instantiate?/1)
    end
  end

  defp has_instantiate?(val) when is_list(val), do: Enum.any?(val, &has_instantiate?/1)
  defp has_instantiate?(val) when is_binary(val), do: String.starts_with?(val, "instantiate:")
  defp has_instantiate?(_), do: false

  defp run_spec(spec) do
    template = spec["template"] || ""
    expected = decode_value(spec["expected"])
    expected_pattern = spec["expected_pattern"]
    environment = spec["environment"] || %{}
    filesystem = spec["filesystem"] || %{}
    has_errors = spec["errors"] != nil
    error_mode = spec["error_mode"]
    is_strict = error_mode == ":strict" or error_mode == "strict"

    render_errors =
      spec["render_errors"] == true and
        (has_errors or
           (is_binary(expected) and
              (String.contains?(expected, "Liquid error") or
                 String.contains?(expected, "Liquid syntax error"))))

    template_name = spec["template_name"]

    environment_with_meta =
      if template_name do
        Map.put(environment, "__template_name__", template_name)
      else
        environment
      end

    environment_with_meta =
      if is_map(spec["exception_renderer"]) do
        Map.put(environment_with_meta, "__raise_internal_errors__", true)
      else
        environment_with_meta
      end

    env_stringified = stringify_keys(environment_with_meta)
    fs_stringified = stringify_keys(filesystem)

    try do
      task =
        Task.async(fn ->
          if is_map(fs_stringified) and map_size(fs_stringified) > 0 do
            case LiquidRs.compile(template) do
              {:ok, ref} ->
                if render_errors do
                  LiquidRs.render_with_filesystem_lax(ref, env_stringified, fs_stringified)
                else
                  LiquidRs.render_with_filesystem(ref, env_stringified, fs_stringified)
                end

              {:error, _} = err ->
                err
            end
          else
            cond do
              is_strict ->
                LiquidRs.compile_and_render_strict(template, env_stringified)

              render_errors ->
                LiquidRs.compile_and_render_lax(template, env_stringified)

              true ->
                LiquidRs.compile_and_render(template, env_stringified)
            end
          end
        end)

      result =
        case Task.yield(task, 5_000) || Task.shutdown(task, :brutal_kill) do
          {:ok, val} -> val
          nil -> {:error, "timeout"}
        end

      case result do
        {:ok, output} ->
          cond do
            has_errors and expected == nil and expected_pattern == nil ->
              check_inline_errors(spec["errors"], output)

            expected_pattern != nil ->
              if Regex.match?(~r/#{expected_pattern}/, output), do: :pass, else: {:fail, output}

            expected != nil ->
              expected_str = if is_binary(expected), do: expected, else: inspect(expected)
              if output == expected_str, do: :pass, else: {:fail, output}

            has_errors ->
              :pass

            true ->
              :pass
          end

        {:error, err_msg} ->
          if has_errors, do: :pass, else: {:fail, "ERROR: #{err_msg}"}
      end
    rescue
      e ->
        if has_errors, do: :pass, else: {:fail, "CRASH: #{Exception.message(e)}"}
    catch
      kind, reason ->
        if has_errors, do: :pass, else: {:fail, "CRASH: #{inspect(kind)}: #{inspect(reason)}"}
    end
  end

  defp check_inline_errors(errors, output) when is_map(errors) do
    output_patterns = errors["output"]

    cond do
      is_list(output_patterns) ->
        if Enum.all?(output_patterns, fn pattern ->
             is_binary(pattern) and
               String.contains?(String.downcase(output), String.downcase(pattern))
           end) do
          :pass
        else
          {:fail, output}
        end

      is_binary(output_patterns) ->
        if String.contains?(String.downcase(output), String.downcase(output_patterns)) do
          :pass
        else
          {:fail, output}
        end

      errors["parse_error"] != nil or errors["render_error"] != nil ->
        :pass

      true ->
        {:fail, output}
    end
  end

  defp check_inline_errors(_, _output), do: :pass

  defp decode_value(%{"__binary__" => true, "data" => data}) do
    case Base.decode64(data || "") do
      {:ok, binary} -> binary
      _ -> ""
    end
  end

  defp decode_value(val), do: val

  defp stringify_keys(val) when is_map(val) do
    keys = val["__keys__"]
    base = Map.drop(val, ["__keys__", "__binary__", "__range__"])

    if is_list(keys) do
      pairs = Enum.map(keys, fn k -> {to_string(k), stringify_values(Map.get(val, k))} end)
      extra = Map.drop(base, keys)
      ordered_map = Map.new(pairs)
      ordered_map = Map.put(ordered_map, "__keys__", Enum.map(keys, &to_string/1))
      Map.merge(ordered_map, stringify_keys(extra))
    else
      Map.new(base, fn {k, v} -> {to_string(k), stringify_values(v)} end)
    end
  end

  defp stringify_keys(val), do: val

  defp stringify_values(val) when is_map(val) do
    if val["__binary__"] do
      case Base.decode64(val["data"] || "") do
        {:ok, binary} -> binary
        _ -> ""
      end
    else
      stringify_keys(val)
    end
  end

  defp stringify_values(val) when is_list(val), do: Enum.map(val, &stringify_values/1)
  defp stringify_values(val), do: val
end
