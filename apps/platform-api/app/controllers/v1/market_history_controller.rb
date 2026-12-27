module V1
  # Daily closes for clients released before /v1/market/bars.
  class MarketHistoryController < ApplicationController
    include ProviderReadLimit

    MAX_POINTS = 400

    def show
      snapshot = MarketHistory::YahooAdapter.new.fetch(symbol: params[:symbol], range: "1y")
      render json: { symbol: snapshot.symbol, currency: snapshot.currency, range: "1y",
        points: snapshot.bars.last(MAX_POINTS).map { |bar| bar.slice(:timestamp, :close) } }
    end
  end
end
