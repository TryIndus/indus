# Rejects a well-formed symbol that the market data provider does not know, before it is saved. A provider outage does
# not block the write: the symbol is then accepted as it is.
class KnownSymbol
  TIMEOUT = 3

  def self.verify!(record)
    record.validate!
    return if FundamentalsProvider.default.fetch_many(symbols: [ record.symbol ], timeout: TIMEOUT).key?(record.symbol)

    record.errors.add(:symbol, "was not found")
    raise ActiveRecord::RecordInvalid.new(record)
  rescue FundamentalsProvider::Error => error
    Rails.logger.warn(event: "symbol_check_unavailable", error_class: error.class.name)
  end
end
