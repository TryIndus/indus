Rails.application.routes.draw do
  # Dots belong to the symbol (BRK.B, SHOP.TO), not to a response format.
  symbol = { symbol: %r{[^/]+} }

  get "/healthz", to: "health#live"
  get "/readyz", to: "health#ready"

  namespace :v1 do
    resource :me, only: %i[show update], controller: "me"
    resources :favorites, only: %i[index create destroy]
    resources :portfolios do
      resources :positions, only: %i[index create update destroy]
    end
    resources :reports, only: %i[index show create destroy]
    post "reports/:id/cancel", to: "reports#cancel"
    get "market/summary", to: "market#summary"
    get "market/history/:symbol", to: "market_history#show", constraints: symbol
    get "market/bars/:symbol", to: "market_bars#show", constraints: symbol
    get "instruments/search", to: "instruments#search"
    get "fundamentals/:symbol", to: "fundamentals#show", constraints: symbol
    post "explanations", to: "explanations#create"
    post "chat", to: "chat#create"
  end

  scope "/api" do
    namespace :v1 do
      resource :me, only: %i[show update], controller: "me"
      resources :favorites, only: %i[index create destroy]
      resources :portfolios do
        resources :positions, only: %i[index create update destroy]
      end
      resources :reports, only: %i[index show create destroy]
      post "reports/:id/cancel", to: "reports#cancel"
      get "market/summary", to: "market#summary"
      get "market/history/:symbol", to: "market_history#show", constraints: symbol
      get "market/bars/:symbol", to: "market_bars#show", constraints: symbol
      get "instruments/search", to: "instruments#search"
      get "fundamentals/:symbol", to: "fundamentals#show", constraints: symbol
      post "explanations", to: "explanations#create"
      post "chat", to: "chat#create"
    end
  end
end
