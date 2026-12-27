require "rails_helper"
require "puma"
require "puma/configuration"

RSpec.describe "Puma configuration" do
  # AI requests hold a thread while the model provider is slow, so some threads must stay free for every other page.
  it "keeps threads free beside the AI requests and within the database pool" do
    configuration = Puma::Configuration.new(config_files: [ Rails.root.join("config/puma.rb").to_s ])
    configuration.load
    configuration.clamp

    expect(configuration.options[:max_threads].to_i).to be >= AiSlots::TOTAL + 3
    expect(configuration.options[:max_threads].to_i).to be <= ActiveRecord::Base.connection_pool.size
  end
end
