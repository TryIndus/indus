require "rails_helper"

RSpec.describe ExpiredRecordCleanup do
  let(:user) { User.create!(issuer: "issuer", external_subject: "cleanup", email: "cleanup@example.test", display_name: "Cleanup") }

  def record(key, expires_at)
    IdempotencyRecord.create!(user: user, key: key, request_fingerprint: "fingerprint", expires_at: expires_at)
  end

  it "deletes only expired records, at most once an hour" do
    clock = class_double(Time, current: Time.current)
    cleanup = described_class.new(clock: clock)
    live = record("live-request-0001", 1.hour.from_now)
    record("expired-request-01", 1.minute.ago)

    cleanup.run_if_due
    expect(IdempotencyRecord.pluck(:id)).to eq([ live.id ])

    record("expired-request-02", 1.minute.ago)
    cleanup.run_if_due
    expect(IdempotencyRecord.count).to eq(2)

    allow(clock).to receive(:current).and_return(61.minutes.from_now)
    cleanup.run_if_due
    expect(IdempotencyRecord.count).to eq(0)
  end

  it "keeps the shared loop running when the database refuses" do
    allow(IdempotencyRecord).to receive(:delete_expired).and_raise(ActiveRecord::StatementInvalid)

    expect { described_class.new.run_if_due }.not_to raise_error
  end
end
