# Stands in for Sidekiq.redis so cached answers never leak between examples.
class MemoryRedis
  attr_reader :commands

  def initialize
    @values = {}
    @commands = []
  end

  def call(*command)
    return yield(self) if block_given?

    @commands << command
    name, key, value = command
    name == "SET" ? @values[key] = value : @values[key]
  end
end
