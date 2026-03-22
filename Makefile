.PHONY: build test spec bench lint fmt clean setup specs-json

setup:
	git submodule update --init --recursive
	ruby scripts/convert_specs.rb
	mix deps.get
	mix compile

build:
	mix compile

test:
	mix test

spec:
	mix run test/spec_runner.exs

specs-json:
	ruby scripts/convert_specs.rb

bench:
	mix run test/bench.exs

bench-ruby:
	ruby test/bench_ruby.rb

bench-compare:
	mix run test/bench_compare.exs

lint:
	mix format --check-formatted
	cd native/liquid_nif && cargo fmt --check
	cd native/liquid_nif && cargo clippy --all-targets -- -D warnings
	cd native/liquid_nif && cargo test --lib

fmt:
	mix format
	cd native/liquid_nif && cargo fmt

check:
	cd native/liquid_nif && cargo check

docs:
	mix docs

clean:
	mix clean
	cd native/liquid_nif && cargo clean
