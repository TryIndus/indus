require "digest"

# Metric explanations depend only on public fundamentals, so every user shares them. The key covers the whole requested
# list because the names reach the prompt: one caller's unusual list can never change what another caller reads.
class InsightCache
  # Explanations quote price-based figures such as P/E, so they cannot outlive the numbers beside them for long.
  TTL = 1.hour
  UNAVAILABLE = [ RedisClient::Error, ConnectionPool::TimeoutError, JSON::ParserError ].freeze

  def self.default = new

  def initialize(redis: Sidekiq.method(:redis)) = @redis = redis

  def read(symbol:, metrics:)
    value = @redis.call { |connection| connection.call("GET", key(symbol, metrics)) }
    value && JSON.parse(value)
  rescue *UNAVAILABLE => error
    report(error)
  end

  def write(symbol:, metrics:, value:)
    @redis.call { |connection| connection.call("SET", key(symbol, metrics), value.to_json, "EX", TTL.to_i) }
  rescue *UNAVAILABLE => error
    report(error)
  end

  private

  def key(symbol, metrics)
    version = ModelGateway::TASKS.dig("metric_explanations", :prompt_version)
    "insights:#{version}:#{symbol}:#{Digest::SHA256.hexdigest(metrics.sort.to_json)}"
  end

  def report(error)
    Rails.logger.warn("insight cache unavailable: #{error.class}")
    nil
  end
end
