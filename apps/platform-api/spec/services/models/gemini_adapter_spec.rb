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
    def adapter_for(outcomes, requested, timeouts = [], waits: [])
      success = fixture
      transport = Object.new
      transport.define_singleton_method(:start) do |*, **options, &block|
        timeouts << options.fetch(:read_timeout)
        http = Object.new
        http.define_singleton_method(:request) do |request|
          model = request.path[%r{models/([^:]+):}, 1]
          requested << model
          outcome = outcomes.fetch(model)
          outcome = outcome.many? ? outcome.shift : outcome.first if outcome.is_a?(Array)
          raise outcome if outcome.is_a?(Class)

          response = Net::HTTPResponse::CODE_TO_OBJ.fetch(outcome).new("1.1", outcome, "response")
          response.instance_variable_set(:@read, true)
          response.body = success
          response
        end
        block.call(http)
      end
      described_class.new(api_key: "key", model: "main", fallback_model: "backup", report_model: "large", transport: transport)
        .tap { |adapter| allow(adapter).to receive(:sleep) { |seconds| waits << seconds } }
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
      outcomes = { "large" => Net::ReadTimeout, "main" => Net::ReadTimeout, "backup" => "200" }
      adapter_for(outcomes, [], timeouts).generate(prompt: "hello", purpose: "financial_chat")
      adapter_for(outcomes.merge("main" => "200"), [], timeouts).generate(prompt: "hello", purpose: "research_report")

      expect(timeouts).to eq([ 12, 20, 27, 27 ])
    end

    it "keeps trying both models while they are overloaded" do
      requested, waits = [], []
      adapter = adapter_for({ "main" => "503", "backup" => %w[503 503 503 200] }, requested, waits: waits)

      expect(adapter.generate(prompt: "hello", purpose: "financial_chat").model).to eq("backup")
      expect(requested).to eq(%w[main backup] * 4)
      expect(waits).to eq([ 1, 3, 6 ])
    end

    it "stops retrying after the last wait or once someone has waited too long" do
      { 0 => 8, 25 => 2 }.each do |elapsed, attempts|
        requested = []
        adapter = adapter_for({ "main" => "503", "backup" => "503" }, requested)
        allow(adapter).to receive(:monotonic_now).and_return(0, elapsed)

        expect { adapter.generate(prompt: "hello", purpose: "metric_explanations") }.to raise_error(ModelGateway::Error, /HTTP 503/)
        expect(requested.length).to eq(attempts)
      end
    end

    it "retries an overload when the other model is out of quota or hangs, but not a quota on its own" do
      { [ "503", "429" ] => 8, [ "503", Net::ReadTimeout ] => 8, [ "429", "429" ] => 2 }.each do |(main, backup), attempts|
        requested = []
        expect { adapter_for({ "main" => main, "backup" => backup }, requested).generate(prompt: "hello", purpose: "financial_chat") }
          .to raise_error(ModelGateway::Error)
        expect(requested.length).to eq(attempts)
      end
    end

    it "starts reports with the larger model and leaves their retries to the job" do
      requested = []
      adapter_for({ "large" => "200" }, requested).generate(prompt: "hello", purpose: "research_report")
      expect { adapter_for({ "large" => "503", "main" => "503" }, requested).generate(prompt: "hello", purpose: "research_report") }
        .to raise_error(ModelGateway::Error, /HTTP 503/)
      expect(requested).to eq(%w[large large main])
    end

    it "spends the small daily quota of the larger model only on reports" do
      allow(ENV).to receive(:fetch).and_call_original
      allow(ENV).to receive(:fetch).with("GEMINI_API_KEY").and_return("key")
      adapter = described_class.from_env
      expect(adapter.instance_variable_get(:@models)).to eq(%w[gemini-3.5-flash-lite gemini-3.1-flash-lite])
      expect(adapter.instance_variable_get(:@report_models)).to eq(%w[gemini-3.8-flash gemini-3.5-flash-lite])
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
