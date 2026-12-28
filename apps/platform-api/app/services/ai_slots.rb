# Bounds how many requests wait on the model provider at once, so slow answers cannot take every API thread.
# The count is per process, like the threads it protects.
class AiSlots
  LimitExceeded = Class.new(StandardError)
  TOTAL = 5
  PER_USER = 3

  def self.default = DEFAULT

  def initialize(total: TOTAL, per_user: PER_USER)
    @total = total
    @per_user = per_user
    @held = Hash.new(0)
    @mutex = Mutex.new
  end

  def hold(user_id)
    acquire(user_id)
    begin
      yield
    ensure
      release(user_id)
    end
  end

  private

  def acquire(user_id)
    @mutex.synchronize do
      raise LimitExceeded, "too many AI requests in progress" if @held[user_id] >= @per_user || @held.values.sum >= @total

      @held[user_id] += 1
    end
  end

  def release(user_id)
    @mutex.synchronize do
      @held[user_id] -= 1
      @held.delete(user_id) unless @held[user_id].positive?
    end
  end

  DEFAULT = new
end
