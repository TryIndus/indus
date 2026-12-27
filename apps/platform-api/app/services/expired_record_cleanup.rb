# Deletes expired idempotency records once an hour from the loop that already runs in every environment.
class ExpiredRecordCleanup
  INTERVAL = 1.hour

  def initialize(clock: Time) = @clock = clock

  def run_if_due
    return if @next_run && @clock.current < @next_run

    @next_run = @clock.current + INTERVAL
    IdempotencyRecord.delete_expired(now: @clock.current)
  rescue ActiveRecord::ActiveRecordError => error
    # Event delivery shares this loop and must not stop because a cleanup failed.
    Rails.logger.warn(event: "expired_record_cleanup_failed", error_class: error.class.name)
    nil
  end
end
