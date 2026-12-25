require "rails_helper"

RSpec.describe MarketHistory::YahooAdapter do
  class FakeHistoryTransport
    attr_reader :request

    def initialize(body:) = @body = body

    def start(*)
      owner = self
      yield Object.new.tap { |http| http.define_singleton_method(:request) do |request|
        owner.instance_variable_set(:@request, request)
        Net::HTTPOK.new("1.1", "200", "OK").tap do |response|
          response.instance_variable_set(:@read, true)
          response.body = owner.instance_variable_get(:@body)
        end
      end }
    end
  end

  def chart_body(timestamps, closes, meta: { currency: "USD" })
    quote = { open: closes, high: closes, low: closes, close: closes, volume: closes.map { |close| close && 10 } }
    { chart: { result: [ { meta: meta, timestamp: timestamps, indicators: { quote: [ quote ] } } ] } }.to_json
  end

  def rejecting_transport(response_class, code)
    Class.new do
      define_singleton_method(:start) do |*, &block|
        response = response_class.new("1.1", code, "Rejected")
        block.call(Object.new.tap { |http| http.define_singleton_method(:request) { |_request| response } })
      end
    end
  end

  it "returns normalized bars and skips incomplete ones" do
    body = { chart: { result: [ { meta: { currency: "USD", exchangeTimezoneName: "America/New_York" },
      timestamp: [ 1_700_000_000, 1_700_043_200, 1_700_086_400 ], indicators: { quote: [ {
        open: [ 188, nil, 190 ], high: [ 190, nil, 192 ], low: [ 187, nil, 189 ], close: [ 189.5, nil, 191.25 ],
        volume: [ 100, nil, nil ] } ] } } ] } }.to_json
    transport = FakeHistoryTransport.new(body: body)

    snapshot = described_class.new(transport: transport).fetch(symbol: "aapl", range: "1y")

    expect(snapshot.symbol).to eq("AAPL")
    expect(snapshot.bars).to eq([
      { timestamp: "2023-11-14T22:13:20Z", open: 188, high: 190, low: 187, close: 189.5, volume: 100 },
      { timestamp: "2023-11-15T22:13:20Z", open: 190, high: 192, low: 189, close: 191.25, volume: 0 }
    ])
    expect(snapshot.timezone).to eq("America/New_York")
    expect(URI.decode_www_form(transport.request.uri.query).to_h)
      .to eq("range" => "1y", "interval" => "1d", "events" => "history")
  end

  it "pages back within the provider's intraday retention and excludes the boundary bar" do
    before = 25.days.ago.change(usec: 0)
    transport = FakeHistoryTransport.new(body: chart_body([ before.to_i - 60, before.to_i ], [ 1.0, 2.0 ]))

    snapshot = described_class.new(transport: transport).fetch(symbol: "AAPL", range: "1d", before: before)

    expect(snapshot.bars.pluck(:close)).to eq([ 1.0 ])
    query = URI.decode_www_form(transport.request.uri.query).to_h
    expect(query).to include("interval" => "1m", "period2" => before.to_i.to_s)
    expect(query["period1"].to_i).to be_within(5).of(29.days.ago.to_i)
  end

  it "folds the live session into the current week" do
    monday = Time.utc(2026, 12, 21, 5)
    body = chart_body([ (monday - 7.days).to_i, monday.to_i, (monday + 2.days).to_i ], [ 1.0, 3.0, 2.0 ])

    bars = described_class.new(transport: FakeHistoryTransport.new(body: body)).fetch(symbol: "AAPL", range: "5y").bars

    expect(bars.length).to eq(2)
    expect(bars.last).to include(timestamp: "2026-12-21T05:00:00Z", open: 3.0, high: 3.0, low: 2.0, close: 2.0, volume: 20)
  end

  it "keeps the only weekly bar of a new listing" do
    transport = FakeHistoryTransport.new(body: chart_body([ 1_700_000_000 ], [ 12.5 ]))

    expect(described_class.new(transport: transport).fetch(symbol: "NEWCO", range: "5y").bars.pluck(:close)).to eq([ 12.5 ])
  end

  it "converts prices quoted in pence to pounds" do
    transport = FakeHistoryTransport.new(body: chart_body([ 1_700_000_000 ], [ 3836 ], meta: { currency: "GBp" }))

    snapshot = described_class.new(transport: transport).fetch(symbol: "SHEL.L")

    expect(snapshot.currency).to eq("GBP")
    expect(snapshot.bars.first).to include(open: 38.36, high: 38.36, low: 38.36, close: 38.36, volume: 10)
  end

  it "reports the end of history instead of an outage when no older bars exist" do
    adapter = described_class.new(transport: rejecting_transport(Net::HTTPUnprocessableEntity, "422"))

    expect { adapter.fetch(symbol: "AAPL", range: "1y", before: 40.years.ago) }
      .to raise_error(FundamentalsProvider::NotFound)
    expect { described_class.new(transport: instance_double(Class)).fetch(symbol: "AAPL", range: "1d", before: 40.days.ago) }
      .to raise_error(FundamentalsProvider::NotFound)
    expect { adapter.fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::Error, "market history provider unavailable")
  end

  it "rejects provider bars whose series do not line up" do
    body = { chart: { result: [ { meta: {}, timestamp: [ 1, 2 ], indicators: { quote: [ { close: [ 1 ] } ] } } ] } }.to_json

    expect { described_class.new(transport: FakeHistoryTransport.new(body: body)).fetch(symbol: "AAPL") }
      .to raise_error(FundamentalsProvider::Error, "market history provider returned invalid data")
  end

  it "requests the provider spelling of a crypto pair and keeps the Indus symbol" do
    transport = FakeHistoryTransport.new(body: chart_body([ 1_700_000_000 ], [ 47_000 ]))

    expect(described_class.new(transport: transport).fetch(symbol: "BTC/USD").symbol).to eq("BTC/USD")
    expect(transport.request.uri.path).to end_with("/BTC-USD")
  end

  it "reports an unknown symbol as not found rather than an outage" do
    transport = rejecting_transport(Net::HTTPNotFound, "404")

    expect { described_class.new(transport: transport).fetch(symbol: "NOPE") }
      .to raise_error(FundamentalsProvider::NotFound)
  end

  it "rejects malformed symbols before provider access" do
    expect { described_class.new(transport: instance_double(Class)).fetch(symbol: "bad symbol") }
      .to raise_error(FundamentalsProvider::InvalidSymbol)
  end
end
