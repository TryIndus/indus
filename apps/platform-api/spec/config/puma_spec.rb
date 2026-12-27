require "rails_helper"
require "puma"
require "puma/configuration"

RSpec.describe "Puma configuration" do
  # AI requests hold a thread while the model provider is slow, so too few threads let them block every page.
  it "serves as many requests at once as the database pool allows" do
    configuration = Puma::Configuration.new(config_files: [ Rails.root.join("config/puma.rb").to_s ])
    configuration.load
    configuration.clamp

    expect(configuration.options[:max_threads].to_i).to eq(5)
    expect(configuration.options[:max_threads].to_i).to be <= ActiveRecord::Base.connection_pool.size
  end
end
