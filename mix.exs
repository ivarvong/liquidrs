defmodule Liquidrs.MixProject do
  use Mix.Project

  @version "0.1.0"
  @source_url "https://github.com/ivarvong/liquidrs"

  def project do
    [
      app: :liquidrs,
      version: @version,
      elixir: "~> 1.17",
      elixirc_paths: elixirc_paths(Mix.env()),
      start_permanent: Mix.env() == :prod,
      deps: deps(),
      name: "LiquidRs",
      description: "Shopify Liquid template renderer in Rust, exposed via Rustler NIF",
      source_url: @source_url,
      homepage_url: @source_url,
      package: package(),
      docs: docs()
    ]
  end

  def application do
    [
      extra_applications: [:logger]
    ]
  end

  defp elixirc_paths(:test), do: ["lib", "test/support"]
  defp elixirc_paths(_), do: ["lib"]

  defp deps do
    [
      {:rustler, "~> 0.37.3"},
      {:yaml_elixir, "~> 2.9", only: [:dev, :test]},
      {:jason, "~> 1.4"},
      {:benchee, "~> 1.5", only: :dev},
      {:solid, "~> 1.2.3", only: :dev},
      {:ex_doc, "~> 0.34", only: :dev, runtime: false}
    ]
  end

  defp package do
    [
      licenses: ["MIT"],
      links: %{
        "GitHub" => @source_url,
        "Changelog" => "#{@source_url}/blob/main/CHANGELOG.md"
      },
      files: ~w(lib native/liquid_nif/src native/liquid_nif/Cargo.toml
                native/liquid_nif/.cargo mix.exs README.md LICENSE CHANGELOG.md)
    ]
  end

  defp docs do
    [
      main: "readme",
      extras: ["README.md", "CHANGELOG.md", "CONTRIBUTING.md", "LICENSE"],
      source_ref: "v#{@version}"
    ]
  end
end
