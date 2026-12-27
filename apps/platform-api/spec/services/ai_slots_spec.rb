require "rails_helper"

RSpec.describe AiSlots do
  # Holds slots by nesting, as concurrent requests would.
  def holding(slots, *users, &block)
    return block.call if users.empty?

    slots.hold(users.first) { holding(slots, *users.drop(1), &block) }
  end

  it "bounds one person and everyone together, and frees slots afterwards" do
    slots = described_class.new(total: 3, per_user: 2)

    holding(slots, "a", "a") do
      expect { slots.hold("a") { nil } }.to raise_error(described_class::LimitExceeded)
      slots.hold("b") { expect { slots.hold("c") { nil } }.to raise_error(described_class::LimitExceeded) }
      expect(slots.hold("c") { :admitted }).to eq(:admitted)
    end
    expect { slots.hold("a") { raise "provider failure" } }.to raise_error("provider failure")
    expect(holding(slots, "a", "a") { :admitted }).to eq(:admitted)
  end
end
