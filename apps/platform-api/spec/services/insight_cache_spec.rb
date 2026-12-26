require "rails_helper"

RSpec.describe InsightCache do
  let(:redis) { MemoryRedis.new }
  let(:cache) { described_class.new(redis: redis) }

  it "returns a stored answer whatever the metric order, and expires it after an hour" do
    cache.write(symbol: "AAPL", metrics: %w[revenue ebitda], value: { explanations: [ "x" ] })

    expect(cache.read(symbol: "AAPL", metrics: %w[ebitda revenue])).to eq("explanations" => [ "x" ])
    expect(cache.read(symbol: "MSFT", metrics: %w[revenue ebitda])).to be_nil
    expect(redis.commands.first.last(2)).to eq([ "EX", 3_600 ])
  end

  it "does not reuse answers written by an older prompt" do
    cache.write(symbol: "AAPL", metrics: %w[revenue], value: {})
    stub_const("ModelGateway::TASKS", { "metric_explanations" => { prompt_version: "next" } })
    expect(cache.read(symbol: "AAPL", metrics: %w[revenue])).to be_nil
  end

  it "behaves as empty when Redis is unavailable" do
    down = described_class.new(redis: ->(&) { raise RedisClient::CannotConnectError })
    expect(down.read(symbol: "AAPL", metrics: %w[revenue])).to be_nil
    expect(down.write(symbol: "AAPL", metrics: %w[revenue], value: {})).to be_nil
  end
end
