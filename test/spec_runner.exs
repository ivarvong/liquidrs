{_passed, failed, _total} = SpecRunner.run(verbose: Enum.member?(System.argv(), "--verbose"))

max_allowed_failures = 31

if failed > max_allowed_failures do
  IO.puts("\nFAILED: #{failed} failures exceeds threshold of #{max_allowed_failures}")
  exit({:shutdown, 1})
end
