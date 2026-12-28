ENV["RAILS_ENV"] ||= "test"
ENV["COGNITO_JWT_ISSUER"] ||= "https://cognito-idp.us-east-1.amazonaws.com/test-pool"
ENV["COGNITO_CLIENT_ID"] ||= "test-client"
ENV["COGNITO_USERINFO_URL"] ||= "https://indus-test.auth.us-east-1.amazoncognito.com/oauth2/userInfo"

require_relative "support/coverage"
require File.expand_path("../config/environment", __dir__)
abort("The Rails environment is running in production mode!") if Rails.env.production?
require "rspec/rails"
require "spec_helper"
require_relative "support/memory_redis"

begin
  ActiveRecord::Migration.maintain_test_schema!
rescue ActiveRecord::PendingMigrationError => error
  abort error.to_s
end

RSpec.configure do |config|
  config.use_transactional_fixtures = false
  config.infer_spec_type_from_file_location!

  config.before do
    connection = ApplicationRecord.connection
    unless connection.pool.db_config.database.to_s.match?(/(?:\A|_)test(?:\z|_)/)
      raise "refusing to clean a database that is not explicitly named as a test database"
    end
    tables = connection.tables - %w[ar_internal_metadata schema_migrations]
    connection.execute("TRUNCATE TABLE #{tables.map { |table| connection.quote_table_name(table) }.join(', ')} RESTART IDENTITY CASCADE")
    allow(InsightCache).to receive(:default).and_return(InsightCache.new(redis: MemoryRedis.new))
  end

  # Saving a symbol looks it up, so request specs know every symbol unless they say otherwise.
  config.before(type: :request) do
    provider = instance_double(Fundamentals::YahooAdapter)
    allow(provider).to receive(:fetch_many) { |symbols:, **| symbols.index_with { |symbol| symbol } }
    allow(FundamentalsProvider).to receive(:default).and_return(provider)
  end
end
