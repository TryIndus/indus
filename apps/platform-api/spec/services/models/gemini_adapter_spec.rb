require "rails_helper"

RSpec.describe Models::GeminiAdapter do
  class FakeGeminiTransport
    attr_reader :request, :options

    def initialize(body:, status: "200") = (@body, @status = body, status)

    def start(*, **options)
      @options = options
      http = Object.new
      owner = self
      http.define_singleton_method(:request) do |request|
        owner.instance_variable_set(:@request, request)
        response = Net::HTTPResponse::CODE_TO_OBJ.fetch(owner.instance_variable_get(:@status)).new("1.1", owner.instance_variable_get(:@status), "response")
        response.instance_variable_set(:@read, true)
        response.body = owner.instance_variable_get(:@body)
        response
      end
      yield http
    end
  end

  let(:fixture) { file_fixture("gemini_success.json").read }

  it "normalizes provider content and usage" do
    transport = FakeGeminiTransport.new(body: fixture)
    schema = { type: "object", required: [ "message" ] }
    result = described_class.new(api_key: "not-a-real-key", model: "gemini-test", transport: transport)
      .generate(prompt: "Explain revenue", purpose: "metric_explanation", response_schema: schema)

    expect(result.to_h).to eq(text: "Revenue increased 12% year over year.", model: "gemini-test",
      usage: { "promptTokenCount" => 10, "candidatesTokenCount" => 8, "totalTokenCount" => 18 })
    expect(transport.request["x-goog-api-key"]).to eq("not-a-real-key")
    expect(JSON.parse(transport.request.body)).to include("generationConfig" => include(
      "responseMimeType" => "application/json", "thinkingConfig" => { "thinkingLevel" => "low" },
      "responseSchema" => schema.stringify_keys))
  end

  it "waits longer for a report than for an interactive answer" do
    transport = FakeGeminiTransport.new(body: fixture)
    adapter = described_class.new(api_key: "key", model: "gemini-test", transport: transport)

    adapter.generate(prompt: "hello", purpose: "financial_chat")
    expect(transport.options).to include(read_timeout: 20)
    adapter.generate(prompt: "hello", purpose: "research_report")
    expect(transport.options).to include(read_timeout: 27)
  end

  it "fails closed when the provider returns no content" do
    transport = FakeGeminiTransport.new(body: '{"candidates":[]}')
    adapter = described_class.new(api_key: "key", model: "gemini-test", transport: transport)
    expect { adapter.generate(prompt: "hello", purpose: "test") }.to raise_error(ModelGateway::Error, /no content/)
  end

  it "turns missing provider configuration into a bounded gateway error" do
    allow(ENV).to receive(:fetch).with("GEMINI_API_KEY").and_raise(KeyError)
    expect { described_class.from_env }.to raise_error(ModelGateway::Error, /not configured/)
  end

  it "classifies provider throttling and availability failures without returning their body" do
    {
      "429" => :rate_limited,
      "500" => :unavailable
    }.each do |status, category|
      adapter = described_class.new(api_key: "key", model: "gemini-test",
        transport: FakeGeminiTransport.new(body: "sensitive provider payload", status: status))

      expect { adapter.generate(prompt: "hello", purpose: "test") }
        .to raise_error(ModelGateway::Error) { |error|
          expect(error.category).to eq(category)
          expect(error.message).not_to include("sensitive")
        }
    end
  end

  describe "falling back to a second model" do
    def adapter_for(outcomes, requested, timeouts = [])
      success = fixture
      transport = Object.new
      transport.define_singleton_method(:start) do |*, **options, &block|
        timeouts << options.fetch(:read_timeout)
        http = Object.new
        http.define_singleton_method(:request) do |request|
          model = request.path[%r{models/([^:]+):}, 1]
          requested << model
          outcome = outcomes.fetch(model)
          outcome = outcome.shift if outcome.is_a?(Array)
          raise outcome if outcome.is_a?(Class)

          response = Net::HTTPResponse::CODE_TO_OBJ.fetch(outcome).new("1.1", outcome, "response")
          response.instance_variable_set(:@read, true)
          response.body = success
          response
        end
        block.call(http)
      end
      described_class.new(api_key: "key", model: "main", fallback_model: "backup", transport: transport)
    end

    it "answers with the second model when the first is busy, out of quota, or too slow" do
      [ "503", "429", Net::ReadTimeout ].each do |outcome|
        requested = []
        result = adapter_for({ "main" => outcome, "backup" => "200" }, requested).generate(prompt: "hello", purpose: "test")

        expect(result.model).to eq("backup")
        expect(requested).to eq(%w[main backup])
      end
    end

    it "gives up on the first model sooner when someone is waiting for the answer" do
      timeouts = []
      outcomes = { "main" => Net::ReadTimeout, "backup" => "200" }
      adapter_for(outcomes, [], timeouts).generate(prompt: "hello", purpose: "financial_chat")
      adapter_for(outcomes, [], timeouts).generate(prompt: "hello", purpose: "research_report")

      expect(timeouts).to eq([ 12, 20, 27, 27 ])
    end

    it "tries an overloaded last model once more, except for reports" do
      { "financial_chat" => %w[main backup backup], "research_report" => %w[main backup] }.each do |purpose, expected|
        requested = []
        adapter = adapter_for({ "main" => "503", "backup" => %w[503 200] }, requested)
        allow(adapter).to receive(:sleep)
        if purpose == "research_report"
          expect { adapter.generate(prompt: "hello", purpose: purpose) }.to raise_error(ModelGateway::Error, /HTTP 503/)
        else
          expect(adapter.generate(prompt: "hello", purpose: purpose).model).to eq("backup")
        end
        expect(requested).to eq(expected)
      end
    end

    it "does not repeat a request the provider rejected" do
      requested = []
      expect { adapter_for({ "main" => "400", "backup" => "200" }, requested).generate(prompt: "hello", purpose: "test") }
        .to raise_error(ModelGateway::Error, /HTTP 400/)
      expect(requested).to eq(%w[main])
    end

    it "reports the failure when both models are unavailable" do
      expect { adapter_for({ "main" => "503", "backup" => Net::ReadTimeout }, []).generate(prompt: "hello", purpose: "test") }
        .to raise_error(ModelGateway::Error) { |error| expect(error.category).to eq(:unavailable) }
    end
  end

  it "classifies malformed JSON and network timeouts" do
    malformed = described_class.new(api_key: "key", model: "gemini-test",
      transport: FakeGeminiTransport.new(body: "provider payload"))
    expect { malformed.generate(prompt: "hello", purpose: "test") }
      .to raise_error(ModelGateway::Error) { |error| expect(error.category).to eq(:invalid_response) }

    transport = Class.new do
      def self.start(*) = raise(Timeout::Error)
    end
    unavailable = described_class.new(api_key: "key", model: "gemini-test", transport: transport)
    expect { unavailable.generate(prompt: "hello", purpose: "test") }
      .to raise_error(ModelGateway::Error) { |error| expect(error.category).to eq(:unavailable) }
  end
end
