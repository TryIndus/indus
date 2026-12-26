require "net/http"
require "timeout"

module MarketHistory
  Snapshot = Data.define(:symbol, :currency, :timezone, :range, :bars)

  class YahooAdapter
    ENDPOINT = "https://query1.finance.yahoo.com/v8/finance/chart".freeze
    DEFAULT_TIMEOUT = 10
    MAX_BARS = 2_000
    DEFAULT_RANGE = "1d"
    # Yahoo keeps intraday bars for a limited time and rejects any window that starts before it.
    RANGES = {
      "1d" => { interval: "1m", window: "1d", page: 5.days, retention: 29.days },
      "5d" => { interval: "5m", window: "5d", page: 20.days, retention: 59.days },
      "1m" => { interval: "60m", window: "1mo", page: 120.days, retention: 729.days },
      "6m" => { interval: "1d", window: "6mo", page: 730.days },
      "1y" => { interval: "1d", window: "1y", page: 730.days },
      "5y" => { interval: "1wk", window: "5y", page: 3650.days }
    }.freeze

    def initialize(transport: Net::HTTP) = @transport = transport

    # Returns the latest bars for a range, or with `before` the page of older bars that precedes it.
    def fetch(symbol:, range: DEFAULT_RANGE, before: nil)
      definition = RANGES.fetch(range)
      normalized = normalized_symbol(symbol)
      uri = URI("#{ENDPOINT}/#{URI.encode_www_form_component(YahooSymbol.to_provider(normalized))}")
      uri.query = URI.encode_www_form(window(definition, before).merge(interval: definition[:interval], events: "history"))
      request = Net::HTTP::Get.new(uri, { "Accept" => "application/json", "User-Agent" => "Indus/1.0" })
      response = Timeout.timeout(DEFAULT_TIMEOUT) do
        @transport.start(uri.host, uri.port, use_ssl: true, open_timeout: 3, read_timeout: DEFAULT_TIMEOUT) do |http|
          http.request(request)
        end
      end
      raise FundamentalsProvider::NotFound, "symbol history not found" if response.is_a?(Net::HTTPNotFound)
      # Asking for bars from before the first trade is a client error to Yahoo, but only the end of history here.
      raise FundamentalsProvider::NotFound, "no older history" if before && response.code.to_i.in?([ 400, 422 ])
      raise FundamentalsProvider::Error, "market history provider unavailable" unless response.is_a?(Net::HTTPSuccess)

      result = JSON.parse(response.body).dig("chart", "result", 0)
      raise FundamentalsProvider::NotFound, "symbol history not found" unless result.is_a?(Hash)

      bars = parse_bars(result)
      bars = fold_live_week(bars) if definition[:interval] == "1wk"
      bars = bars.select { |bar| bar[:timestamp] < before.utc.iso8601 } if before
      raise FundamentalsProvider::NotFound, "symbol history not found" if bars.empty?

      currency = YahooCurrency.code(result.dig("meta", "currency").to_s).upcase
      currency = "USD" unless currency.match?(/\A[A-Z]{3}\z/)
      timezone = result.dig("meta", "exchangeTimezoneName").to_s
      timezone = "UTC" unless timezone.match?(/\A[A-Za-z0-9_+\-\/]{1,64}\z/)
      Snapshot.new(symbol: normalized, currency: currency, timezone: timezone, range: range,
        bars: bars.last(MAX_BARS))
    rescue JSON::ParserError, SocketError, SystemCallError, Timeout::Error => error
      raise FundamentalsProvider::Error, "market history provider failed: #{error.class}"
    end

    private

    def window(definition, before)
      return { range: definition[:window] } unless before

      oldest = definition[:retention]&.ago || Time.at(0)
      raise FundamentalsProvider::NotFound, "no older history" if before <= oldest

      { period1: [ before - definition[:page], oldest ].max.to_i, period2: before.to_i }
    end

    def parse_bars(result)
      timestamps = result["timestamp"]
      return [] if timestamps.nil?

      quote = result.dig("indicators", "quote", 0)
      series = quote.is_a?(Hash) ? quote.values_at("open", "high", "low", "close", "volume") : []
      unless timestamps.is_a?(Array) && series.length == 5 &&
          series.all? { |values| values.is_a?(Array) && values.length == timestamps.length }
        raise FundamentalsProvider::Error, "market history provider returned invalid data"
      end

      currency = result.dig("meta", "currency")
      timestamps.zip(*series).filter_map do |timestamp, *prices, volume|
        next unless [ timestamp, *prices ].all? { |value| value.is_a?(Numeric) && value.finite? }

        open, high, low, close = prices.map { |price| YahooCurrency.amount(price, currency) }
        { timestamp: Time.at(timestamp).utc.iso8601, open: open, high: high, low: low, close: close, volume: volume.to_i }
      end
    end

    # Yahoo appends today's trading as its own bar after the current week's bar.
    def fold_live_week(bars)
      *earlier, week, live = bars
      return bars unless live && Time.iso8601(live[:timestamp]) - Time.iso8601(week[:timestamp]) < 6.days

      earlier << week.merge(high: [ week[:high], live[:high] ].max, low: [ week[:low], live[:low] ].min,
        close: live[:close], volume: week[:volume] + live[:volume])
    end

    def normalized_symbol(symbol)
      normalized = symbol.to_s.upcase
      valid = normalized.match?(/\A[A-Z0-9]+(?:[.\/-][A-Z0-9]+)?\z/) && normalized.length <= 20
      raise FundamentalsProvider::InvalidSymbol, "invalid symbol" unless valid

      normalized
    end
  end
end
