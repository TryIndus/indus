import { currencyCode, money } from './format'

export type Metrics = Record<string, number | string | null>

const metricLabels: Record<string, string> = {
  regularMarketPrice: 'Market Price', regularMarketChangePercent: 'Daily Change', regularMarketDayHigh: 'Day High', regularMarketDayLow: 'Day Low',
  regularMarketVolume: 'Volume', fiftyTwoWeekHigh: '52-Week High', fiftyTwoWeekLow: '52-Week Low', shortName: 'Company', market_cap: 'Market Cap',
  trailing_pe_ratio: 'P/E Ratio', revenue_ttm: 'Revenue (TTM)', gross_profit_ttm: 'Gross Profit (TTM)', operating_income_ttm: 'Operating Income (TTM)',
  net_income_ttm: 'Net Income (TTM)', ebitda_ttm: 'EBITDA (TTM)', diluted_eps_ttm: 'Diluted EPS (TTM)', operating_cash_flow_ttm: 'Operating Cash Flow (TTM)',
  free_cash_flow_ttm: 'Free Cash Flow (TTM)', total_assets: 'Total Assets', total_debt: 'Total Debt', stockholders_equity: 'Stockholders’ Equity',
  cash_and_equivalents: 'Cash & Equivalents', current_assets: 'Current Assets', current_liabilities: 'Current Liabilities', gross_margin: 'Gross Margin',
  operating_margin: 'Operating Margin', net_margin: 'Net Margin', current_ratio: 'Current Ratio', debt_to_equity: 'Debt to Equity',
  sector: 'Sector', industry: 'Industry', shares_outstanding: 'Shares Outstanding', enterprise_value: 'Enterprise Value', price_to_sales: 'P/S Ratio', price_to_book: 'P/B Ratio',
  ev_to_sales: 'EV/Sales', ev_to_ebitda: 'EV/EBITDA', ebitda_margin: 'EBITDA Margin', return_on_assets: 'Return on Assets', return_on_equity: 'Return on Equity', revenue_growth: 'Revenue Growth (YoY)',
}
const priceMetrics = new Set(['regularMarketPrice', 'regularMarketDayHigh', 'regularMarketDayLow', 'fiftyTwoWeekHigh', 'fiftyTwoWeekLow'])
const compactCurrencyMetrics = new Set(['market_cap', 'enterprise_value', 'revenue_ttm', 'gross_profit_ttm', 'operating_income_ttm', 'net_income_ttm', 'ebitda_ttm', 'operating_cash_flow_ttm', 'free_cash_flow_ttm', 'total_assets', 'total_debt', 'stockholders_equity', 'cash_and_equivalents', 'current_assets', 'current_liabilities'])
const ratioMetrics = new Set(['trailing_pe_ratio', 'price_to_sales', 'price_to_book', 'ev_to_sales', 'ev_to_ebitda', 'current_ratio', 'debt_to_equity'])
const quoteCurrencyMetrics = new Set([...priceMetrics, 'market_cap', 'enterprise_value'])
const percentMetrics = new Set(['gross_margin', 'operating_margin', 'net_margin', 'ebitda_margin', 'return_on_assets', 'return_on_equity', 'revenue_growth'])

export function numericMetric(value: number | string | null | undefined) { return typeof value === 'number' ? value : undefined }
export function metricLabel(key: string) {
  if (metricLabels[key]) return metricLabels[key]
  return key.replaceAll('_', ' ').replace(/([a-z0-9])([A-Z])/g, '$1 $2').replace(/\b\w/g, character => character.toUpperCase())
}
export function metricValue(key: string, value: number | string | null, metrics: Metrics) {
  if (value === null) return '—'
  if (typeof value === 'string') return value
  const currency = currencyCode(quoteCurrencyMetrics.has(key) ? metrics.currency : metrics.financialCurrency ?? metrics.currency)
  if (priceMetrics.has(key) || key === 'diluted_eps_ttm') return money(value, currency)
  if (compactCurrencyMetrics.has(key)) return money(value, currency, { notation: 'compact', minimumFractionDigits: 0, maximumFractionDigits: 2 })
  if (key === 'regularMarketVolume' || key === 'shares_outstanding') return new Intl.NumberFormat('en-US', { notation: 'compact', maximumFractionDigits: 1 }).format(value)
  if (key === 'regularMarketChangePercent') return `${value.toFixed(2)}%`
  if (percentMetrics.has(key)) return `${(value * 100).toFixed(1)}%`
  if (ratioMetrics.has(key)) return `${value.toFixed(2)}×`
  return new Intl.NumberFormat('en-US', { maximumFractionDigits: 2 }).format(value)
}
export function buildResearchBrief(symbol: string, metrics: Metrics) {
  const company = typeof metrics.shortName === 'string' ? metrics.shortName : symbol
  const sentences: string[] = []
  const price = numericMetric(metrics.regularMarketPrice); const marketCap = numericMetric(metrics.market_cap); const pe = numericMetric(metrics.trailing_pe_ratio)
  if (price !== undefined) sentences.push(`${company} is trading at ${money(price, currencyCode(metrics.currency))}${marketCap !== undefined ? ` with a market capitalization of ${metricValue('market_cap', marketCap, metrics)}` : ''}${pe !== undefined ? ` and a trailing P/E ratio of ${metricValue('trailing_pe_ratio', pe, metrics)}` : ''}.`)
  const revenue = numericMetric(metrics.revenue_ttm); const income = numericMetric(metrics.net_income_ttm); const margin = numericMetric(metrics.net_margin); const cashFlow = numericMetric(metrics.free_cash_flow_ttm)
  if (revenue !== undefined) sentences.push(`Over the trailing twelve months, revenue was ${metricValue('revenue_ttm', revenue, metrics)}${income !== undefined ? ` and net income was ${metricValue('net_income_ttm', income, metrics)}` : ''}${margin !== undefined ? `, producing a ${metricValue('net_margin', margin, metrics)} net margin` : ''}${cashFlow !== undefined ? `; free cash flow was ${metricValue('free_cash_flow_ttm', cashFlow, metrics)}` : ''}.`)
  const cash = numericMetric(metrics.cash_and_equivalents); const debt = numericMetric(metrics.total_debt); const currentRatio = numericMetric(metrics.current_ratio)
  const balance = [
    cash !== undefined && `${metricValue('cash_and_equivalents', cash, metrics)} in cash and equivalents`,
    debt !== undefined && `${metricValue('total_debt', debt, metrics)} in total debt`,
    currentRatio !== undefined && `a current ratio of ${metricValue('current_ratio', currentRatio, metrics)}`,
  ].filter(part => part !== false)
  if (balance.length > 0) sentences.push(`The latest balance sheet shows ${new Intl.ListFormat('en-US').format(balance)}.`)
  return sentences.join(' ') || `Provider fundamentals are available for ${company}, but there is not enough normalized evidence to produce a financial summary.`
}

const groupDefinitions = [
  { title: 'Valuation', keys: ['market_cap', 'enterprise_value', 'trailing_pe_ratio', 'price_to_sales', 'price_to_book', 'ev_to_sales', 'ev_to_ebitda', 'diluted_eps_ttm'] },
  { title: 'Profitability', keys: ['gross_margin', 'operating_margin', 'ebitda_margin', 'net_margin', 'return_on_equity', 'return_on_assets'] },
  { title: 'Growth and cash flow', keys: ['revenue_ttm', 'revenue_growth', 'gross_profit_ttm', 'operating_income_ttm', 'ebitda_ttm', 'net_income_ttm', 'operating_cash_flow_ttm', 'free_cash_flow_ttm'] },
  { title: 'Balance sheet', keys: ['cash_and_equivalents', 'total_debt', 'debt_to_equity', 'current_ratio', 'stockholders_equity', 'total_assets', 'current_assets', 'current_liabilities', 'shares_outstanding'] },
  { title: 'Trading', keys: ['regularMarketDayHigh', 'regularMarketDayLow', 'fiftyTwoWeekHigh', 'fiftyTwoWeekLow', 'regularMarketVolume'] },
]
// Shown in the page header, or only needed to format the other values.
const groupedElsewhere = new Set(['shortName', 'sector', 'industry', 'currency', 'financialCurrency', 'regularMarketPrice', 'regularMarketChangePercent'])

export function metricGroups(metrics: Metrics): { title: string; keys: string[] }[] {
  const grouped = new Set(groupDefinitions.flatMap(group => group.keys))
  const other = Object.keys(metrics).filter(key => !grouped.has(key) && !groupedElsewhere.has(key))
  return [...groupDefinitions, { title: 'Other', keys: other }]
    .map(group => ({ ...group, keys: group.keys.filter(key => metrics[key] !== undefined && metrics[key] !== null) }))
    .filter(group => group.keys.length > 0)
}

export const metricDefinitions: Record<string, string> = {
  market_cap: 'What the market says the whole company is worth: share price times shares outstanding.',
  enterprise_value: 'Market cap plus debt, minus cash. Roughly what it would cost to buy the business outright.',
  trailing_pe_ratio: 'What investors pay for each dollar of the last twelve months of profit.',
  price_to_sales: 'Market cap divided by the last twelve months of revenue. Useful when profit is small or negative.',
  price_to_book: 'Market cap divided by stockholders’ equity, the accounting value left after debts.',
  ev_to_sales: 'Enterprise value divided by revenue. Unlike P/S, it accounts for debt and cash.',
  ev_to_ebitda: 'Enterprise value divided by EBITDA. Often used to compare companies with different debt levels.',
  diluted_eps_ttm: 'Profit per share over twelve months, counting shares that options and convertibles could add.',
  gross_margin: 'The share of revenue left after the direct cost of what was sold.',
  operating_margin: 'The share of revenue left after running costs, before interest and tax.',
  ebitda_margin: 'EBITDA as a share of revenue.',
  net_margin: 'The share of revenue left as profit after every cost, including interest and tax.',
  return_on_equity: 'Net income divided by stockholders’ equity. Heavy debt or buybacks can push it up.',
  return_on_assets: 'Net income divided by total assets: how much profit the company earns from what it owns.',
  revenue_ttm: 'Sales over the last twelve months.',
  revenue_growth: 'The latest quarter’s revenue compared with the same quarter a year earlier.',
  gross_profit_ttm: 'Revenue minus the direct cost of what was sold, over twelve months.',
  operating_income_ttm: 'Profit from the core business before interest and tax, over twelve months.',
  ebitda_ttm: 'Operating income with depreciation and amortization added back, over twelve months.',
  net_income_ttm: 'Profit after every cost, including interest and tax, over twelve months.',
  operating_cash_flow_ttm: 'Cash produced by the day-to-day business over twelve months.',
  free_cash_flow_ttm: 'Operating cash flow minus capital spending: cash free for debt, dividends, or buybacks.',
  cash_and_equivalents: 'Cash and holdings that can be turned into cash almost immediately.',
  total_debt: 'All short-term and long-term borrowing.',
  debt_to_equity: 'Total debt divided by stockholders’ equity. Higher means more of the business is funded by borrowing.',
  current_ratio: 'Current assets divided by current liabilities: whether the next year’s bills are covered.',
  stockholders_equity: 'What is left for shareholders after subtracting all liabilities from all assets.',
  total_assets: 'Everything the company owns that has accounting value.',
  current_assets: 'Cash and anything expected to become cash within a year.',
  current_liabilities: 'Bills and debts due within a year.',
  shares_outstanding: 'All shares currently held by investors.',
  regularMarketDayHigh: 'The highest price in the latest session.',
  regularMarketDayLow: 'The lowest price in the latest session.',
  fiftyTwoWeekHigh: 'The highest price in the last year.',
  fiftyTwoWeekLow: 'The lowest price in the last year.',
  regularMarketVolume: 'How much was traded in the latest session.',
}
