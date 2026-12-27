require "net/http"
require "timeout"

module Fundamentals
  class YahooAdapter < FundamentalsProvider
    ENDPOINT = "https://query1.finance.yahoo.com/v7/finance/spark".freeze
    TIMESERIES_ENDPOINT = "https://query1.finance.yahoo.com/ws/fundamentals-timeseries/v1/finance/timeseries".freeze
    SEARCH_ENDPOINT = "https://query1.finance.yahoo.com/v1/finance/search".freeze
    MAX_BATCH_SIZE = 25
    QUOTE_FIELDS = %w[regularMarketPrice regularMarketChangePercent regularMarketDayHigh regularMarketDayLow
      regularMarketVolume fiftyTwoWeekHigh fiftyTwoWeekLow shortName currency].freeze
    PRICE_FIELDS = %w[regularMarketPrice regularMarketDayHigh regularMarketDayLow fiftyTwoWeekHigh fiftyTwoWeekLow].freeze
    DEFAULT_TIMEOUT = 10
    REQUEST_FAILURES = [ ArgumentError, IOError, JSON::ParserError, Net::HTTPBadResponse, Net::ProtocolError,
      OpenSSL::SSL::SSLError, SocketError, SystemCallError, Timeout::Error ].freeze
    # Yahoo often omits total revenue; operating revenue then stands in for it. Earlier entries win.
    TIMESERIES_METRICS = {
      "trailingMarketCap" => "market_cap",
      "trailingPeRatio" => "trailing_pe_ratio",
      "trailingTotalRevenue" => "revenue_ttm",
      "trailingOperatingRevenue" => "revenue_ttm",
      "trailingGrossProfit" => "gross_profit_ttm",
      "trailingOperatingIncome" => "operating_income_ttm",
      "trailingNetIncome" => "net_income_ttm",
      "trailingEBITDA" => "ebitda_ttm",
      "trailingDilutedEPS" => "diluted_eps_ttm",
      "trailingOperatingCashFlow" => "operating_cash_flow_ttm",
      "trailingFreeCashFlow" => "free_cash_flow_ttm",
      "quarterlyTotalAssets" => "total_assets",
      "quarterlyTotalDebt" => "total_debt",
      "quarterlyStockholdersEquity" => "stockholders_equity",
      "quarterlyCashAndCashEquivalents" => "cash_and_equivalents",
      "quarterlyCurrentAssets" => "current_assets",
      "quarterlyCurrentLiabilities" => "current_liabilities",
      "quarterlyOrdinarySharesNumber" => "shares_outstanding"
    }.freeze
    # Inputs for derived metrics only; these are not published themselves.
    DEPRECIATION = "trailingDepreciationAndAmortization".freeze
    REPORTED_PE = "quarterlyPeRatio".freeze
    QUARTERLY_REVENUE = %w[quarterlyTotalRevenue quarterlyOperatingRevenue].freeze
    TIMESERIES_TYPES = [ *TIMESERIES_METRICS.keys, DEPRECIATION, REPORTED_PE, *QUARTERLY_REVENUE ].freeze

    def initialize(transport: Net::HTTP) = @transport = transport

    def fetch(symbol:)
      normalized = normalized_symbol(symbol)
      snapshot = fetch_many(symbols: [ normalized ], timeout: DEFAULT_TIMEOUT).fetch(normalized)
      with_profile(enrich(snapshot))
    rescue KeyError
      raise NotFound, "symbol not found"
    end

    def fetch_many(symbols:, timeout:)
      normalized = symbols.map { |symbol| normalized_symbol(symbol) }.uniq
      raise Error, "fundamentals batch is empty" if normalized.empty?
      raise Error, "fundamentals batch is too large" if normalized.length > MAX_BATCH_SIZE
      timeout = Float(timeout)
      raise Error, "fundamentals provider deadline exceeded" unless timeout.positive?

      requested = normalized.group_by { |symbol| YahooSymbol.to_provider(symbol) }
      uri = URI(ENDPOINT)
      uri.query = URI.encode_www_form(symbols: requested.keys.join(","), range: "1d", interval: "1d")
      request = Net::HTTP::Get.new(uri, { "Accept" => "application/json", "User-Agent" => "Indus/1.0" })
      response = Timeout.timeout(timeout) do
        @transport.start(uri.host, uri.port, use_ssl: true, open_timeout: [ 3, timeout ].min,
          read_timeout: [ DEFAULT_TIMEOUT, timeout ].min) do |http|
          http.request(request)
        end
      end
      return {} if response.is_a?(Net::HTTPNotFound)
      raise Error, "fundamentals provider unavailable" unless response.is_a?(Net::HTTPSuccess)

      quotes = JSON.parse(response.body).dig("spark", "result")
      raise Error, "fundamentals provider returned invalid data" unless quotes.is_a?(Array)

      as_of = Time.current
      quotes.flat_map do |quote|
        meta = quote.dig("response", 0, "meta")
        next [] unless meta.is_a?(Hash)

        requested.fetch(quote["symbol"].to_s.upcase, []).map do |symbol|
          [ symbol, FundamentalsSnapshot.new(symbol: symbol, as_of: as_of, metrics: quote_metrics(meta),
            source_reference: "yahoo:spark:#{symbol}") ]
        end
      end.to_h
    rescue *REQUEST_FAILURES => error
      raise Error, "fundamentals provider failed: #{error.class}"
    end

    private

    def quote_metrics(meta)
      currency = meta["currency"]
      metrics = meta.slice(*QUOTE_FIELDS)
      PRICE_FIELDS.each { |field| metrics[field] = YahooCurrency.amount(metrics[field], currency) if metrics.key?(field) }
      metrics["currency"] = YahooCurrency.code(currency) if currency
      metrics
    end

    def enrich(snapshot)
      uri = URI("#{TIMESERIES_ENDPOINT}/#{URI.encode_www_form_component(YahooSymbol.to_provider(snapshot.symbol))}")
      uri.query = URI.encode_www_form(
        type: TIMESERIES_TYPES.join(","),
        period1: 5.years.ago.to_i,
        period2: Time.current.to_i
      )
      request = Net::HTTP::Get.new(uri, { "Accept" => "application/json", "User-Agent" => "Indus/1.0" })
      response = Timeout.timeout(DEFAULT_TIMEOUT) do
        @transport.start(uri.host, uri.port, use_ssl: true, open_timeout: 3, read_timeout: DEFAULT_TIMEOUT) do |http|
          http.request(request)
        end
      end
      raise Error, "fundamentals timeseries unavailable" unless response.is_a?(Net::HTTPSuccess)

      rows = JSON.parse(response.body).dig("timeseries", "result")
      raise Error, "fundamentals timeseries returned invalid data" unless rows.is_a?(Array)

      metrics = TIMESERIES_METRICS.each_with_object({}) do |(provider_key, name), result|
        latest = series(rows, provider_key).last
        value = latest&.dig("reportedValue", "raw")
        next if result.key?(name) || !value.is_a?(Numeric)

        result[name] = value
        # Statements can be reported in another currency than the quote, e.g. TWD for TSM.
        result["financialCurrency"] = latest["currencyCode"] if name == "revenue_ttm" && latest["currencyCode"].present?
      end
      add_derived_metrics!(metrics, rows)
      add_valuation_metrics!(metrics, snapshot.metrics, series(rows, REPORTED_PE).last&.dig("reportedValue", "raw"))
      metrics.compact!

      FundamentalsSnapshot.new(symbol: snapshot.symbol, as_of: snapshot.as_of,
        metrics: snapshot.metrics.merge(metrics), source_reference: snapshot.source_reference)
    rescue Error, *REQUEST_FAILURES => error
      Rails.logger.warn(event: "fundamentals_timeseries_unavailable", symbol: snapshot.symbol,
        error_class: error.class.name)
      snapshot
    end

    def with_profile(snapshot)
      return snapshot if snapshot.symbol.include?("/")

      provider_symbol = YahooSymbol.to_provider(snapshot.symbol)
      uri = URI(SEARCH_ENDPOINT)
      uri.query = URI.encode_www_form(q: provider_symbol, quotesCount: 5, newsCount: 0)
      request = Net::HTTP::Get.new(uri, { "Accept" => "application/json", "User-Agent" => "Indus/1.0" })
      response = Timeout.timeout(3) do
        @transport.start(uri.host, uri.port, use_ssl: true, open_timeout: 3, read_timeout: 3) { |http| http.request(request) }
      end
      raise Error, "company profile unavailable" unless response.is_a?(Net::HTTPSuccess)

      quotes = JSON.parse(response.body)["quotes"]
      quote = quotes.find { |candidate| candidate["symbol"] == provider_symbol } if quotes.is_a?(Array)
      profile = (quote || {}).slice("sector", "industry").select { |_, value| value.is_a?(String) && value.present? }
      snapshot.with(metrics: snapshot.metrics.merge(profile))
    rescue Error, *REQUEST_FAILURES => error
      Rails.logger.warn(event: "company_profile_unavailable", symbol: snapshot.symbol, error_class: error.class.name)
      snapshot
    end

    def series(rows, provider_key)
      rows.find { |row| row[provider_key].is_a?(Array) }&.fetch(provider_key)&.compact || []
    end

    def add_derived_metrics!(metrics, rows)
      depreciation = series(rows, DEPRECIATION).last&.dig("reportedValue", "raw")
      if metrics["operating_income_ttm"] && depreciation.is_a?(Numeric)
        metrics["ebitda_ttm"] ||= metrics["operating_income_ttm"] + depreciation
      end
      metrics["revenue_growth"] = QUARTERLY_REVENUE.lazy.filter_map { |key| yearly_growth(series(rows, key)) }.first
      metrics["ebitda_margin"] = ratio(metrics["ebitda_ttm"], metrics["revenue_ttm"])
      metrics["return_on_assets"] = ratio(metrics["net_income_ttm"], metrics["total_assets"])
      metrics["return_on_equity"] = ratio(metrics["net_income_ttm"], metrics["stockholders_equity"])
      metrics["gross_margin"] = ratio(metrics["gross_profit_ttm"], metrics["revenue_ttm"])
      metrics["operating_margin"] = ratio(metrics["operating_income_ttm"], metrics["revenue_ttm"])
      metrics["net_margin"] = ratio(metrics["net_income_ttm"], metrics["revenue_ttm"])
      metrics["current_ratio"] = ratio(metrics["current_assets"], metrics["current_liabilities"])
      metrics["debt_to_equity"] = ratio(metrics["total_debt"], metrics["stockholders_equity"])
    end

    # Compares the latest quarter with the same quarter a year earlier.
    def yearly_growth(quarters)
      latest = quarters.last
      return unless latest

      year_ago = Date.iso8601(latest["asOfDate"].to_s).prev_year
      previous = quarters.find { |quarter| (Date.iso8601(quarter["asOfDate"].to_s) - year_ago).abs <= 20 }
      base = previous&.dig("reportedValue", "raw")
      growth = ratio(latest.dig("reportedValue", "raw"), base)
      growth - 1 if growth && base.positive?
    rescue Date::Error
      nil
    end

    def add_valuation_metrics!(metrics, quote, reported_pe)
      market_cap = metrics["market_cap"] ||= estimated_market_cap(metrics, quote, reported_pe)
      return unless market_cap && quote["currency"] == metrics["financialCurrency"]

      metrics["trailing_pe_ratio"] ||= ratio(market_cap, metrics["net_income_ttm"]) if metrics["net_income_ttm"]&.positive?
      metrics["price_to_sales"] = ratio(market_cap, metrics["revenue_ttm"])
      metrics["price_to_book"] = ratio(market_cap, metrics["stockholders_equity"]) if metrics["stockholders_equity"]&.positive?
      return unless metrics["total_debt"] && metrics["cash_and_equivalents"]

      metrics["enterprise_value"] = market_cap + metrics["total_debt"] - metrics["cash_and_equivalents"]
      metrics["ev_to_sales"] = ratio(metrics["enterprise_value"], metrics["revenue_ttm"])
      metrics["ev_to_ebitda"] = ratio(metrics["enterprise_value"], metrics["ebitda_ttm"]) if metrics["ebitda_ttm"]&.positive?
    end

    # Share counts do not always match the quoted security: TSM trades as a five-share receipt and BRK.B reports
    # class A equivalents. The estimate is kept only when it agrees with the P/E ratio the provider last reported.
    def estimated_market_cap(metrics, quote, reported_pe)
      price, shares, income = quote["regularMarketPrice"], metrics["shares_outstanding"], metrics["net_income_ttm"]
      return unless [ price, shares, income, reported_pe ].all? { |value| value.is_a?(Numeric) && value.positive? }
      return unless quote["currency"] == metrics["financialCurrency"]

      estimate = price * shares
      estimate.round if (estimate / income / reported_pe).between?(0.5, 2)
    end

    def ratio(numerator, denominator)
      return unless numerator.is_a?(Numeric) && denominator.is_a?(Numeric) && !denominator.zero?

      numerator.fdiv(denominator)
    end

    def normalized_symbol(symbol)
      normalized = symbol.to_s.upcase
      valid = normalized.match?(/\A[A-Z0-9]+(?:[.\/-][A-Z0-9]+)?\z/) && normalized.length <= 20
      raise InvalidSymbol, "invalid symbol" unless valid

      normalized
    end
  end
end
