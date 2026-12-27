
# WatchlistQuote


## Properties

Name | Type
------------ | -------------
`symbol` | string
`name` | string
`price` | number
`changePercent` | number
`currency` | string

## Example

```typescript
import type { WatchlistQuote } from ''

// TODO: Update the object below with actual values
const example = {
  "symbol": null,
  "name": null,
  "price": null,
  "changePercent": null,
  "currency": null,
} satisfies WatchlistQuote

console.log(example)

// Convert the instance to a JSON string
const exampleJSON: string = JSON.stringify(example)
console.log(exampleJSON)

// Parse the JSON string back to an object
const exampleParsed = JSON.parse(exampleJSON) as WatchlistQuote
console.log(exampleParsed)
```

[[Back to top]](#) [[Back to API list]](../README.md#api-endpoints) [[Back to Model list]](../README.md#models) [[Back to README]](../README.md)
