module V1
  class MarketBarsController < ApplicationController
    include ProviderReadLimit

    def show
      snapshot = MarketHistory::YahooAdapter.new.fetch(symbol: params[:symbol], range: range, before: before)
      render json: { symbol: snapshot.symbol, currency: snapshot.currency, timezone: snapshot.timezone,
        range: snapshot.range, bars: snapshot.bars }
    end

    private

    def range
      value = params.fetch(:range, MarketHistory::YahooAdapter::DEFAULT_RANGE)
      raise ActionController::BadRequest, "invalid range" unless MarketHistory::YahooAdapter::RANGES.key?(value)

      value
    end

    def before
      Time.iso8601(params[:before].to_s) if params[:before].present?
    rescue ArgumentError
      raise ActionController::BadRequest, "before must be an ISO 8601 timestamp"
    end
  end
end
