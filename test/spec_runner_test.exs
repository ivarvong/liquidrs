defmodule SpecRunnerTest do
  use ExUnit.Case

  @tag timeout: :infinity
  test "core spec suites pass with no regressions" do
    {_passed, failed, total} = SpecRunner.run()

    assert total > 4000, "expected at least 4000 specs to be discovered, got #{total}"

    # Known failures are in shopify_theme_dawn (requires Shopify-specific tags)
    # and a handful of shopify_production_recordings (require runtime drops).
    # This threshold catches regressions while allowing known failures.
    max_allowed_failures = 31

    assert failed <= max_allowed_failures,
           "expected at most #{max_allowed_failures} failures, got #{failed}"
  end
end
