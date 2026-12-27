module V1
  class ExplanationsController < ApplicationController
    def create
      attributes = contract_params(:symbol, :metrics, :as_of, required: %i[symbol metrics])
      symbol = normalized_symbol(attributes[:symbol])
      metrics = attributes[:metrics]
      unless metrics.is_a?(Array) && metrics.length.between?(1, 20) && metrics.uniq.length == metrics.length &&
          metrics.all? { |metric| metric.is_a?(String) && metric.length.between?(1, 80) }
        raise ActionController::BadRequest, "metrics must contain 1 to 20 unique names"
      end
      # A caller that names its own time is asking about that time, so it does not share answers.
      cache = InsightCache.default if attributes[:as_of].blank?
      cached = cache&.read(symbol: symbol, metrics: metrics)
      if cached
        # A shared answer costs no model request, so it has its own, larger limit.
        AiUsageLimiter.new(user: Current.user, operation: "explanation_shared").consume!
        return render json: cached.merge(symbol: symbol, usage: { input_tokens: 0, output_tokens: 0 })
      end

      as_of = attributes[:as_of].present? ? Time.iso8601(attributes[:as_of]) : Time.current
      snapshot, execution = AiSlots.default.hold(Current.user.id) do
        AiUsageLimiter.new(user: Current.user, operation: "explanation").consume!
        fundamentals = FundamentalsProvider.default.fetch(symbol: symbol)
        [ fundamentals, ModelGateway.default.execute(task: "metric_explanations",
          input: { symbol: symbol, metrics: metrics, as_of: as_of.iso8601 },
          evidence: ModelEvidence.for_fundamentals(fundamentals)) ]
      end
      answer = { as_of: as_of.iso8601, explanations: execution.payload.fetch("explanations") }
      # During a provider outage some figures are missing. Do not keep an answer written without them.
      complete = metrics.none? { |metric| snapshot.metrics[metric].nil? }
      cache.write(symbol: symbol, metrics: metrics, value: answer) if cache && complete
      render json: { symbol: symbol, **answer, usage: execution.usage }
    rescue ArgumentError => error
      raise ActionController::BadRequest, error.message
    end

    private

    def waits_on_model? = true

    def normalized_symbol(value)
      value.to_s.upcase.tap do |symbol|
        valid = symbol.length <= 20 && symbol.match?(/\A[A-Z0-9]+(?:[.\/-][A-Z0-9]+)?\z/)
        raise ActionController::BadRequest, "invalid symbol" unless valid
      end
    end
  end
end
