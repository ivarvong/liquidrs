#!/usr/bin/env ruby
# frozen_string_literal: true

# Converts all liquid-spec YAML files to JSON, preserving key order.
# Uses the same YAML loading approach as liquid-spec's own spec_loader.rb:
#   YAML.safe_load(content, permitted_classes: [Symbol, Date, Time, Range], aliases: true)

require "yaml"
require "json"
require "date"
require "fileutils"
require "base64"

SPEC_ROOT = File.expand_path("../liquid-spec/specs", __dir__)
OUTPUT_ROOT = File.expand_path("../specs_json", __dir__)

def sanitize_string(s)
  return s if s.encoding == Encoding::UTF_8 && s.valid_encoding?
  s.encode("UTF-8", "BINARY", invalid: :replace, undef: :replace, replace: "\uFFFD")
end

RECURSIVE_SENTINEL = "__recursive__"

def convert_value(val, seen = {})
  obj_id = val.object_id
  if val.is_a?(Hash) || val.is_a?(Array)
    return RECURSIVE_SENTINEL if seen[obj_id]
    seen = seen.merge(obj_id => true)
  end

  case val
  when Hash
    result = {}
    # Encode key type information:
    # Symbol keys get ":" prefix (:foo → ":foo")
    # Integer keys get "~" prefix (1 → "~1") 
    # String keys are stored as-is
    safe_keys = val.keys.map do |k|
      case k
      when Symbol then ":#{k}"
      when Integer then "~#{k}"
      else sanitize_string(k.to_s)
      end
    end
    result["__keys__"] = safe_keys
    val.each do |k, v|
      encoded_key = case k
                    when Symbol then ":#{k}"
                    when Integer then "~#{k}"
                    else sanitize_string(k.to_s)
                    end
      result[encoded_key] = convert_value(v, seen)
    end
    result
  when Array
    val.map { |v| convert_value(v, seen) }
  when Symbol
    ":#{val}"
  when Date
    val.to_s
  when Time
    val.strftime("%Y-%m-%d %H:%M:%S %z")
  when Range
    { "__range__" => true, "begin" => val.begin, "end" => val.end }
  when Float
    return "NaN" if val.nan?
    return val.positive? ? "Infinity" : "-Infinity" if val.infinite?
    val
  when String
    if val.encoding == Encoding::ASCII_8BIT || !val.valid_encoding?
      { "__binary__" => true, "data" => Base64.strict_encode64(val) }
    else
      val
    end
  else
    val
  end
end

count = 0

Dir.glob(File.join(SPEC_ROOT, "*/")).each do |suite_dir|
  suite_name = File.basename(suite_dir)
  out_suite = File.join(OUTPUT_ROOT, suite_name)
  FileUtils.mkdir_p(out_suite)

  Dir.glob(File.join(suite_dir, "*.yml")).each do |yml_file|
    basename = File.basename(yml_file, ".yml")
    out_file = File.join(out_suite, "#{basename}.json")

    begin
      content = File.read(yml_file)
      data = YAML.safe_load(content, permitted_classes: [Symbol, Date, Time, Range], aliases: true)
      json = JSON.pretty_generate(convert_value(data))
      File.write(out_file, json)
      count += 1
    rescue => e
      $stderr.puts "FAILED: #{yml_file}: #{e.class}: #{e.message.lines.first&.strip}"
    end
  end

  Dir.glob(File.join(suite_dir, "*/template.liquid")).each do |template_path|
    spec_dir = File.dirname(template_path)
    spec_name = File.basename(spec_dir)
    out_spec_dir = File.join(out_suite, spec_name)
    FileUtils.mkdir_p(out_spec_dir)

    FileUtils.cp(template_path, File.join(out_spec_dir, "template.liquid"))

    expected_path = File.join(spec_dir, "expected.html")
    FileUtils.cp(expected_path, File.join(out_spec_dir, "expected.html")) if File.exist?(expected_path)

    env_path = File.join(spec_dir, "environment.yml")
    if File.exist?(env_path)
      begin
        content = File.read(env_path)
        data = YAML.safe_load(content, permitted_classes: [Symbol, Date, Time, Range], aliases: true)
        File.write(File.join(out_spec_dir, "environment.json"), JSON.pretty_generate(convert_value(data)))
      rescue => e
        $stderr.puts "FAILED env: #{env_path}: #{e.class}: #{e.message.lines.first&.strip}"
      end
    end
  end
end

puts "Converted #{count} YAML files to JSON"
