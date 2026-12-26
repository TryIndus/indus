class ModelGateway
  class Error < StandardError
    attr_reader :category

    def initialize(category = :invalid_response, message = "model request failed")
      @category = category
      super(message)
    end
  end

  MAX_PROMPT_BYTES = 16_000
  SOURCE_SCHEMA = {
    type: "object", required: %w[label as_of], properties: {
      label: { type: "string", minLength: 1, maxLength: 200 },
      uri: { type: "string" }, as_of: { type: "string", format: "date-time" }
    }
  }.freeze
  SIGNALS = %w[positive caution negative neutral].freeze
  FIGURE_STYLE = "Margins, growth, and returns are fractions; always write them as percentages (0.276 is 27.6%). Multiples such as " \
    "P/E, current ratio, and debt to equity stay as numbers. Write large amounts compactly ($5.02T, $80.1B) with at most " \
    "two decimals, never print raw field names, and never put sources or timestamps in the text.".freeze
  METRIC_INSTRUCTIONS = "Return exactly one explanation for every requested metric. For each, write one or two compact plain-language sentences under 420 " \
    "characters. Say what the supplied value shows, connect it to another supplied metric, and note the main limitation " \
    "of reading it alone. #{FIGURE_STYLE} Never invent industry averages, peers, trends, causes, or forecasts. Set signal to positive, caution, or negative only when the supplied metrics support it; otherwise use " \
    "neutral.".freeze
  CHAT_INSTRUCTIONS = "Answer the question directly in plain text without Markdown, in short paragraphs separated by a blank " \
    "line. Interpret the supplied figures to answer as far as they allow, including what a multiple or margin implies the " \
    "company must keep delivering, instead of listing them or declining. Limit caveats to one closing sentence. Never invent " \
    "peers, industry averages, news, or forecasts. #{FIGURE_STYLE}".freeze
  REPORT_INSTRUCTIONS = "Write the content as a 500 to 800 word research report in plain text without Markdown. Use these " \
    "headings, each on its own line with a blank line before it: Overview, Valuation, Profitability, Growth and cash flow, " \
    "Balance sheet, Risks, What to check next. Leave out a section the evidence cannot support, and say what is missing. " \
    "#{FIGURE_STYLE} Explain what the figures mean together instead of listing them, and draw risks from " \
    "the figures themselves. Never invent peers, industry averages, news, or forecasts. The summary is two or three sentences with the main conclusion. List " \
    "the key factual claims, at most 12, in claims.".freeze
  TASKS = {
    "metric_explanations" => { prompt_version: "v5", evidence: %w[fundamentals], instructions: METRIC_INSTRUCTIONS },
    "financial_chat" => { prompt_version: "v3", evidence: %w[fundamentals portfolio], instructions: CHAT_INSTRUCTIONS },
    "research_report" => { prompt_version: "v3", evidence: %w[fundamentals portfolio], instructions: REPORT_INSTRUCTIONS }
  }.freeze

  def self.default
    @default ||= new(adapter: Models::GeminiAdapter.from_env)
  end

  def initialize(adapter:) = @adapter = adapter

  def generate(prompt:, purpose:, response_schema: nil)
    raise Error.new(:invalid_request, "prompt is empty") if prompt.blank?
    raise Error.new(:invalid_request, "prompt is too large") if prompt.bytesize > MAX_PROMPT_BYTES

    @adapter.generate(prompt: prompt, purpose: purpose, response_schema: response_schema)
  end

  def execute(task:, input:, evidence: ModelEvidence.empty)
    definition = TASKS.fetch(task) { raise ArgumentError, "unknown model task" }
    prompt = { task: task, prompt_version: definition[:prompt_version], allowed_evidence: definition[:evidence],
      citation_policy: "Citations must exactly match a supplied evidence source; return no other citations.",
      instructions: definition[:instructions], input: input, evidence: evidence.context }.compact.to_json
    result = generate(prompt: prompt, purpose: task, response_schema: response_schema(task, input, evidence))
    payload = JSON.parse(result.text)
    validate_payload!(task, payload, input, evidence.citations)
    usage = { input_tokens: result.usage.fetch("promptTokenCount", 0).to_i,
      output_tokens: result.usage.fetch("candidatesTokenCount", 0).to_i }
    ModelExecution.new(payload: payload, model: result.model, usage: usage, task: task,
      prompt_version: definition[:prompt_version])
  rescue JSON::ParserError
    raise Error.new(:invalid_response, "model response is not valid JSON")
  end

  private

  def validate_payload!(task, payload, input, citations)
    valid = case task
    when "metric_explanations"
      explanations = payload["explanations"]
      payload.keys == [ "explanations" ] && explanations.is_a?(Array) && explanations.length == input.fetch(:metrics).length &&
        explanations.all? do |item|
          item.is_a?(Hash) && (item.keys - [ "signal" ]).sort == %w[explanation metric sources] &&
            item.fetch("signal", "neutral").in?(SIGNALS) &&
            item["metric"].in?(input.fetch(:metrics)) && item["explanation"].to_s.length.between?(1, 5_000) &&
            valid_sources?(item["sources"], citations, required: citations.any?)
        end && explanations.pluck("metric").sort == input.fetch(:metrics).sort
    when "financial_chat"
      message = payload["message"]
      payload.keys.sort == %w[message sources] && message.is_a?(Hash) && message.keys.sort == %w[content role] &&
        message["role"] == "assistant" && message["content"].to_s.length.between?(1, 10_000) &&
        valid_sources?(payload["sources"], citations, required: citations.any?)
    when "research_report"
      valid_report_payload?(payload, input)
    end
    raise Error.new(:invalid_response, "model response does not match the task schema") unless valid
  end

  def valid_report_payload?(payload, input)
    return false unless payload.keys.sort == %w[claims content summary]
    return false unless payload["summary"].is_a?(String) && payload["summary"].length.between?(1, 10_000)
    return false unless payload["content"].is_a?(String) && payload["content"].length.between?(1, 200_000)

    allowed = input.fetch(:evidence).to_h { |source| [ source.fetch("source_id"), source.fetch("as_of") ] }
    claims = payload["claims"]
    claims.is_a?(Array) && claims.length.between?(1, 50) && claims.all? do |claim|
      claim.is_a?(Hash) && claim.keys.sort == %w[as_of sources text] && claim["text"].is_a?(String) &&
        claim["text"].length.between?(1, 5_000) && claim["sources"].is_a?(Array) &&
        claim["sources"].length.between?(1, 10) && claim["sources"].uniq == claim["sources"] &&
        claim["sources"].all? { |source_id| allowed.key?(source_id) } &&
        claim["sources"].any? { |source_id| allowed.fetch(source_id) == claim["as_of"] }
    end
  end

  def valid_sources?(sources, citations, required:)
    return false unless sources.is_a?(Array) && sources.length <= 20
    return false if required && sources.empty?
    return false if citations.empty? && sources.any?

    sources.all? do |source|
      source.is_a?(Hash) && (source.keys - %w[label uri as_of]).empty? && source["label"].to_s.length.between?(1, 200) &&
        valid_source_uri?(source["uri"]) && Time.iso8601(source["as_of"].to_s) && citation_allowed?(source, citations)
    rescue ArgumentError
      false
    end
  end

  def citation_allowed?(source, citations)
    normalized = source.stringify_keys.compact
    citations.any? { |citation| citation.stringify_keys.compact == normalized }
  end

  def valid_source_uri?(value)
    return true if value.nil?
    uri = URI.parse(value.to_s)
    uri.is_a?(URI::HTTP) && uri.host.present?
  rescue URI::InvalidURIError
    false
  end

  # Gemini rejects a schema whose nested length limits multiply into too many states, so the schema carries only the
  # structure and allowlists. validate_payload! enforces lengths and counts.
  def response_schema(task, input, evidence)
    sources = { type: "array", items: source_schema(evidence.citations) }
    sources[evidence.citations.any? ? :minItems : :maxItems] = evidence.citations.any? ? 1 : 0
    case task
    when "metric_explanations"
      { type: "object", required: [ "explanations" ], properties: { explanations: { type: "array", items: { type: "object",
          required: %w[metric explanation signal sources], properties: { metric: { type: "string", enum: input.fetch(:metrics) },
            explanation: { type: "string" },
            signal: { type: "string", enum: SIGNALS }, sources: sources } } } } }
    when "financial_chat"
      { type: "object", required: %w[message sources], properties: {
        message: { type: "object", required: %w[role content], properties: {
          role: { type: "string", enum: [ "assistant" ] }, content: { type: "string" } } },
        sources: sources } }
    when "research_report"
      allowed = input.fetch(:evidence)
      { type: "object", required: %w[summary content claims], properties: {
        summary: { type: "string" }, content: { type: "string" },
        claims: { type: "array", minItems: 1, items: { type: "object", required: %w[text sources as_of],
          properties: { text: { type: "string" },
            sources: { type: "array", minItems: 1,
              items: { type: "string", enum: allowed.map { |source| source.fetch("source_id") }.uniq } },
            as_of: { type: "string", format: "date-time",
              enum: allowed.map { |source| source.fetch("as_of") }.uniq } } } } } }
    end
  end

  def source_schema(citations)
    return SOURCE_SCHEMA if citations.empty?

    properties = {
      label: { type: "string", enum: citations.map { |citation| citation[:label] || citation["label"] }.uniq },
      as_of: { type: "string", format: "date-time",
        enum: citations.map { |citation| citation[:as_of] || citation["as_of"] }.uniq }
    }
    uris = citations.filter_map { |citation| citation[:uri] || citation["uri"] }.uniq
    properties[:uri] = { type: "string", enum: uris } if uris.any?
    { type: "object", required: %w[label as_of], properties: properties }
  end
end
