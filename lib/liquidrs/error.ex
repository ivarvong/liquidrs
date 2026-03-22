defmodule LiquidRs.Error do
  @moduledoc """
  Exception raised by bang variants of `LiquidRs` functions.

  Contains the error message from the Liquid engine (syntax errors, render errors, etc.).
  """
  defexception [:message]

  @impl true
  def message(%__MODULE__{message: message}), do: message
end
