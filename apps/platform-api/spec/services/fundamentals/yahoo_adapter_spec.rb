require "rails_helper"

RSpec.describe Fundamentals::YahooAdapter do
  class FakeFundamentalsTransport
    attr_reader :requests

    def initialize(body: nil, bodies: nil)
      @bodies = bodies || [ body ]
      @requests = []
    end

    def request = requests.last

    def start(*)
      http = Object.new
      owner = self
      http.define_singleton_method(:request) do |request|
        owner.requests << request
        response = Net::HTTPOK.new("1.1", "200", "OK")
        response.instance_variable_set(:@read, true)
        bodies = owner.instance_variable_get(:@bodies)
        response.body = bodies.length > 1 ? bodies.shift : bodies.first
        response
      end
      yield http
    end
  end

  it "normalizes a bounded quote fixture" do
    body = { spark: { result: [ { symbol: "AAPL", response: [ { meta: {
      regularMarketPrice: 218.27, regularMarketChangePercent: 1.1, shortName: "Apple Inc."
    } } ] } ] } }.to_json
    transport = FakeFundamentalsTransport.new(body: body)
    snapshot = described_class.new(transport: transport).fetch(symbol: "aapl")
    expect(snapshot.to_h).to include(symbol: "AAPL", source_reference: "yahoo:spark:AAPL",
      metrics: include("regularMarketPrice" => 218.27, "shortName" => "Apple Inc."))
    expect(transport.request["User-Agent"]).to eq("Indus/1.0")
  end

  it "converts prices quoted in pence to pounds" do
    body = { spark: { result: [ { symbol: "SHEL.L", response: [ { meta: {
      regularMarketPrice: 3836.0, fiftyTwoWeekHigh: 4000, regularMarketVolume: 500, currency: "GBp"
    } } ] } ] } }.to_json

    metrics = described_class.new(transport: FakeFundamentalsTransport.new(body: body))
      .fetch_many(symbols: [ "SHEL.L" ], timeout: 5).fetch("SHEL.L").metrics

    expect(metrics).to eq("regularMarketPrice" => 38.36, "fiftyTwoWeekHigh" => 40.0, "regularMarketVolume" => 500,
      "currency" => "GBP")
  end

  it "adds income, balance-sheet, cash-flow, valuation, and derived metrics" do
    quote = { spark: { result: [ { symbol: "AAPL", response: [ { meta: {
      regularMarketPrice: 218.27, shortName: "Apple Inc."
    } } ] } ] } }.to_json
    timeseries = { timeseries: { result: [
      { trailingMarketCap: [ { reportedValue: { raw: 3_200_000_000_000 } } ] },
      { trailingTotalRevenue: [ { reportedValue: { raw: 400_000_000_000 } } ] },
      { trailingNetIncome: [ { reportedValue: { raw: 100_000_000_000 } } ] },
      { quarterlyCurrentAssets: [ { reportedValue: { raw: 150_000_000_000 } } ] },
      { quarterlyCurrentLiabilities: [ { reportedValue: { raw: 100_000_000_000 } } ] }
    ] } }.to_json
    transport = FakeFundamentalsTransport.new(bodies: [ quote, timeseries ])

    metrics = described_class.new(transport: transport).fetch(symbol: "AAPL").metrics

    expect(metrics).to include("market_cap" => 3_200_000_000_000, "revenue_ttm" => 400_000_000_000,
      "net_income_ttm" => 100_000_000_000, "net_margin" => 0.25, "current_ratio" => 1.5)
    expect(transport.requests.length).to eq(3)
  end

  describe "metrics the provider no longer publishes" do
    def metrics_for(quote:, series:, profile: { quotes: [] })
      rows = series.map do |type, values|
        { type => values.map { |date, raw| { asOfDate: date, currencyCode: "USD", reportedValue: { raw: raw } } } }
      end
      bodies = [ { spark: { result: [ { symbol: "AAPL", response: [ { meta: quote } ] } ] } },
        { timeseries: { result: rows } }, profile ].map(&:to_json)
      described_class.new(transport: FakeFundamentalsTransport.new(bodies: bodies)).fetch(symbol: "AAPL").metrics
    end

    let(:quote) { { regularMarketPrice: 20.0, currency: "USD" } }
    let(:series) do
      { trailingTotalRevenue: [ [ "2026-09-30", 1_000 ] ], trailingNetIncome: [ [ "2026-09-30", 100 ] ],
        trailingOperatingIncome: [ [ "2026-09-30", 150 ] ], trailingDepreciationAndAmortization: [ [ "2026-09-30", 50 ] ],
        quarterlyTotalAssets: [ [ "2026-09-30", 2_000 ] ], quarterlyStockholdersEquity: [ [ "2026-09-30", 500 ] ],
        quarterlyTotalDebt: [ [ "2026-09-30", 300 ] ], quarterlyCashAndCashEquivalents: [ [ "2026-09-30", 100 ] ],
        quarterlyOrdinarySharesNumber: [ [ "2026-09-30", 100 ] ], quarterlyPeRatio: [ [ "2026-09-30", 18.0 ] ],
        quarterlyOperatingRevenue: [ [ "2025-09-30", 200 ], [ "2025-12-31", 230 ], [ "2026-09-30", 250 ] ] }
    end

    it "derives valuation, returns, and growth from reported inputs" do
      expect(metrics_for(quote: quote, series: series)).to include("market_cap" => 2_000, "trailing_pe_ratio" => 20.0,
        "price_to_sales" => 2.0, "price_to_book" => 4.0, "enterprise_value" => 2_200, "ev_to_sales" => 2.2,
        "ebitda_ttm" => 200, "ev_to_ebitda" => 11.0, "ebitda_margin" => 0.2, "return_on_assets" => 0.05,
        "return_on_equity" => 0.2, "revenue_growth" => 0.25)
    end

    it "omits valuation when the share count does not describe the quoted security" do
      receipt = series.merge(quarterlyOrdinarySharesNumber: [ [ "2026-09-30", 500 ] ])
      expect(metrics_for(quote: quote, series: receipt).keys)
        .not_to include("market_cap", "trailing_pe_ratio", "enterprise_value")
      expect(metrics_for(quote: quote.merge(currency: "CAD"), series: series)).not_to include("market_cap")
    end

    it "adds the sector and industry of the exact listing" do
      profile = { quotes: [ { symbol: "AAPL.MX", sector: "Wrong" },
        { symbol: "AAPL", sector: "Technology", industry: "Consumer Electronics" } ] }
      expect(metrics_for(quote: quote, series: series, profile: profile))
        .to include("sector" => "Technology", "industry" => "Consumer Electronics")
    end
  end

  it "falls back to operating revenue so margins survive a missing total revenue series" do
    quote = { spark: { result: [ { symbol: "TSM", response: [ { meta: { regularMarketPrice: 349.85,
      currency: "USD" } } ] } ] } }.to_json
    timeseries = { timeseries: { result: [
      { meta: { type: [ "trailingTotalRevenue" ] } },
      { trailingNetIncome: [ { currencyCode: "TWD", reportedValue: { raw: 50 } } ] },
      { trailingOperatingRevenue: [ { currencyCode: "TWD", reportedValue: { raw: 100 } } ] }
    ] } }.to_json

    metrics = described_class.new(transport: FakeFundamentalsTransport.new(bodies: [ quote, timeseries ]))
      .fetch(symbol: "TSM").metrics

    expect(metrics).to include("revenue_ttm" => 100, "net_margin" => 0.5, "currency" => "USD",
      "financialCurrency" => "TWD")
  end

  it "prefers total revenue over operating revenue" do
    quote = { spark: { result: [ { symbol: "AAPL", response: [ { meta: { regularMarketPrice: 1 } } ] } ] } }.to_json
    timeseries = { timeseries: { result: [
      { trailingOperatingRevenue: [ { reportedValue: { raw: 90 } } ] },
      { trailingTotalRevenue: [ { reportedValue: { raw: 100 } } ] }
    ] } }.to_json

    metrics = described_class.new(transport: FakeFundamentalsTransport.new(bodies: [ quote, timeseries ]))
      .fetch(symbol: "AAPL").metrics

    expect(metrics).to include("revenue_ttm" => 100)
  end

  it "translates crypto pairs and share classes to provider symbols and back" do
    body = { spark: { result: [
      { symbol: "BTC-USD", response: [ { meta: { regularMarketPrice: 47_000 } } ] },
      { symbol: "BRK-B", response: [ { meta: { regularMarketPrice: 585 } } ] },
      { symbol: "SHOP.TO", response: [ { meta: { regularMarketPrice: 256 } } ] }
    ] } }.to_json
    transport = FakeFundamentalsTransport.new(body: body)

    snapshots = described_class.new(transport: transport)
      .fetch_many(symbols: %w[BTC/USD BTC-USD BRK.B SHOP.TO], timeout: 2)

    expect(snapshots.keys).to contain_exactly("BTC/USD", "BTC-USD", "BRK.B", "SHOP.TO")
    expect(snapshots.fetch("BTC/USD").symbol).to eq("BTC/USD")
    expect(URI.decode_www_form(transport.request.uri.query).to_h).to include("symbols" => "BTC-USD,BRK-B,SHOP.TO")
  end

  it "fetches a bounded symbol batch in one provider request" do
    body = { spark: { result: [
      { symbol: "AAPL", response: [ { meta: { regularMarketPrice: 218.27, regularMarketChangePercent: 1.1 } } ] },
      { symbol: "MSFT", response: [ { meta: { regularMarketPrice: 410.0, regularMarketChangePercent: -0.2 } } ] }
    ] } }.to_json
    transport = FakeFundamentalsTransport.new(body: body)

    snapshots = described_class.new(transport: transport).fetch_many(symbols: %w[aapl MSFT], timeout: 2)

    expect(snapshots.keys).to contain_exactly("AAPL", "MSFT")
    expect(URI.decode_www_form(transport.request.uri.query).to_h)
      .to eq("symbols" => "AAPL,MSFT", "range" => "1d", "interval" => "1d")
  end

  it "rejects malformed symbols before making a provider request" do
    transport = instance_double(Class)
    expect { described_class.new(transport: transport).fetch(symbol: "bad symbol") }
      .to raise_error(FundamentalsProvider::Error, /invalid symbol/)
  end

  it "treats dropped and refused connections as a provider outage" do
    [ EOFError, OpenSSL::SSL::SSLError, Net::ReadTimeout, Net::HTTPBadResponse, Errno::ECONNRESET ].each do |failure|
      transport = Class.new { define_singleton_method(:start) { |*, **| raise failure } }

      expect { described_class.new(transport: transport).fetch_many(symbols: [ "AAPL" ], timeout: 3) }
        .to raise_error(FundamentalsProvider::Error, /#{failure}/)
    end
  end

  it "classifies absent, malformed, and unavailable provider responses" do
    empty = FakeFundamentalsTransport.new(body: '{"spark":{"result":[]}}')
    expect { described_class.new(transport: empty).fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::NotFound)

    malformed = FakeFundamentalsTransport.new(body: "sensitive upstream payload")
    expect { described_class.new(transport: malformed).fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::Error, /JSON::ParserError/)

    transport = Class.new do
      def self.start(*) = raise(Timeout::Error)
    end
    expect { described_class.new(transport: transport).fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::Error, /Timeout::Error/)
  end

  it "rejects non-success HTTP responses without exposing their body" do
    transport = Class.new do
      def self.start(*)
        response = Net::HTTPServiceUnavailable.new("1.1", "503", "Unavailable")
        response.instance_variable_set(:@read, true)
        response.body = "sensitive provider payload"
        yield Object.new.tap { |http| http.define_singleton_method(:request) { |_request| response } }
      end
    end

    expect { described_class.new(transport: transport).fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::Error, "fundamentals provider unavailable")
  end
end
