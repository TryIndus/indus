import { config } from 'zod'

// The content security policy forbids evaluating strings as code, which Zod otherwise tries when the first schema is built.
config({ jitless: true })
