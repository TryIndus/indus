require "rails_helper"

RSpec.describe "request limits", type: :request do
  let(:claims) { { "iss" => "https://cognito-idp.us-east-1.amazonaws.com/test-pool", "sub" => "limits-user", "email" => "limits@example.test" } }
  let(:auth) { { "Authorization" => "Bearer token" } }
  let(:key) { "request-limits-0001" }
  let(:gateway) { instance_double(ModelGateway) }
  let(:answer) do
    ModelExecution.new(payload: { "message" => { "role" => "assistant", "content" => "Hello" }, "sources" => [] },
      model: "test", usage: { input_tokens: 1, output_tokens: 1 }, task: "financial_chat", prompt_version: "v3")
  end

  before do
    allow(Authentication).to receive(:verifier).and_return(instance_double(Authentication::TokenVerifier, verify: claims))
    allow(ModelGateway).to receive(:default).and_return(gateway)
  end

  def chat
    post "/v1/chat", params: { messages: [ { role: "user", content: "Hi" } ] }.to_json,
      headers: auth.merge("Idempotency-Key" => key, "Content-Type" => "application/json")
  end

  it "waits for the model outside a database transaction and then replays the stored answer" do
    open_transactions = nil
    allow(gateway).to receive(:execute) do
      open_transactions = ApplicationRecord.connection.open_transactions
      answer
    end

    chat
    expect(response).to have_http_status(:ok)
    expect(open_transactions).to eq(0)
    first = response.body

    chat
    expect(response.body).to eq(first)
    expect(response.headers["Idempotency-Replayed"]).to eq("true")
    expect(gateway).to have_received(:execute).once
    expect(IdempotencyRecord.sole.expires_at).to be > 23.hours.from_now
    expect(AuditEvent.where(action: "chat.create").count).to eq(1)
  end

  it "does not ask the model twice for a request that is still in progress" do
    allow(gateway).to receive(:execute).and_return(answer)
    chat
    IdempotencyRecord.sole.update!(response_status: nil, response_body: nil, expires_at: 1.minute.from_now)

    chat
    expect(response).to have_http_status(:conflict)
    expect(JSON.parse(response.body)).to include("code" => "request_in_progress")

    IdempotencyRecord.sole.update!(expires_at: 1.second.ago)
    chat
    expect(response).to have_http_status(:ok)
  end

  it "frees the key when the model fails, so the same request can be retried" do
    allow(gateway).to receive(:execute).and_raise(ModelGateway::Error.new(:unavailable))
    chat
    expect(response).to have_http_status(:bad_gateway)
    expect(IdempotencyRecord.count).to eq(0)

    allow(gateway).to receive(:execute).and_return(answer)
    chat
    expect(response).to have_http_status(:ok)
  end

  it "asks a caller with too many AI requests to come back soon, without spending quota" do
    allow(AiSlots).to receive(:default).and_return(AiSlots.new(per_user: 0))
    chat
    expect(response).to have_http_status(:too_many_requests)
    expect(response.headers["Retry-After"]).to eq("5")
    expect([ AiUsageWindow.count, IdempotencyRecord.count ]).to all(eq(0))
  end

  it "limits one person's provider reads across endpoints and leaves other people alone" do
    allow(MarketHistory::YahooAdapter).to receive(:new)
      .and_return(instance_double(MarketHistory::YahooAdapter).tap { |adapter| allow(adapter).to receive(:fetch).and_raise(FundamentalsProvider::NotFound) })
    allow(FundamentalsProvider.default).to receive(:fetch).and_raise(FundamentalsProvider::NotFound)

    (ProviderReadLimit::LIMIT - 1).times { get "/v1/market/bars/AAPL", headers: auth }
    get "/v1/fundamentals/AAPL", headers: auth
    expect(response).to have_http_status(:not_found)
    get "/v1/fundamentals/AAPL", headers: auth
    expect(response).to have_http_status(:too_many_requests)
    expect(response.headers["Retry-After"]).to eq("60")

    claims["sub"] = "another-limits-user"
    get "/v1/fundamentals/AAPL", headers: auth
    expect(response).to have_http_status(:not_found)
  end
end
