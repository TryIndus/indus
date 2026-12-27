# Yahoo quotes some exchanges in a hundredth of the currency, e.g. London in pence (GBp). Indus uses whole units.
module YahooCurrency
  MINOR_UNITS = { "GBp" => "GBP", "GBX" => "GBP", "ZAc" => "ZAR", "ILA" => "ILS" }.freeze

  def self.code(currency) = MINOR_UNITS.fetch(currency, currency)

  def self.amount(value, currency)
    MINOR_UNITS.key?(currency) && value.is_a?(Numeric) ? value.fdiv(100) : value
  end
end
