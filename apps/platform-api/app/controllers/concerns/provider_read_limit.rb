# One person's reads that reach the market data provider share a limit, so a flood cannot get the server throttled.
# The count is kept in the process, so it needs no database write per read and cannot fail with another service.
module ProviderReadLimit
  extend ActiveSupport::Concern

  # A chart refreshes once a minute and loads a page per pan, so normal use stays far below this.
  LIMIT = 120
  STORE = ActiveSupport::Cache::MemoryStore.new(size: 1.megabyte)

  included do
    rate_limit to: LIMIT, within: 1.minute, by: -> { Current.user.id }, scope: "provider-reads", store: STORE,
      with: -> { render_rate_limited(retry_after: 1.minute) }
  end
end
