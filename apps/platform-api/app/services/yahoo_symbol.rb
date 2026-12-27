# Translates between Indus symbols (BTC/USD, BRK.B) and Yahoo Finance's spelling (BTC-USD, BRK-B).
module YahooSymbol
  # Yahoo spells US share classes with a dash. Other dotted suffixes are exchanges (SHOP.TO) and pass through.
  SHARE_CLASS = /\A([A-Z0-9]+)\.([AB])\z/

  def self.to_provider(symbol) = symbol.tr("/", "-").sub(SHARE_CLASS, '\1-\2')

  def self.share_class(provider_symbol) = provider_symbol.sub(/\A([A-Z0-9]+)-([AB])\z/, '\1.\2')

  def self.crypto_pair(provider_symbol) = provider_symbol.sub(/\A([A-Z0-9]+)-([A-Z]{3})\z/, '\1/\2')
end
