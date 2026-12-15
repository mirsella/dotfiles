// All percentages in the graph are shares of a full weekly pool. Demand
// stays within each provider; only the display combines the two balances.
const day = 86400
const even = 100 / 7
const routes = [
    { id: "auto", label: "Auto", hint: "Max first, then the earliest reset in its last 24 hours" },
    { id: "soonest-reset", label: "Soonest reset", hint: "Use the available subscription that resets first" },
    { id: "max-first", label: "Max first", hint: "Use Howard first while Max has quota" },
    { id: "ultra-first", label: "Ultra first", hint: "Use Voxride first while Ultra has quota" }
]

function sum(rows, f) {
    return rows.reduce((total, r) => total + f(r), 0)
}

// Each account refills once. Track its balance, since a refilled Max
// can be preferred again before the other subscription resets.
function forecast(accounts, left, rate, routing, events) {
    const balances = accounts.map(a => a.left)
    const preferred = routing === "soonest-reset" ? -1 :
        accounts.findIndex(a => a.plan === (routing === "ultra-first" ? "Ultra" : "Max"))
    function spend(index, demand) {
        const used = Math.min(demand, balances[index])
        balances[index] -= used
        return demand - used
    }
    let previous = 0, shortage = null, expiry = null
    let spare = left
    for (let i = 0; i <= accounts.length; i++) {
        const account = accounts[i]
        const time = account ? account.time : 7
        const demand = (time - previous) * rate
        if (demand > left + 1e-6) {
            if (!events) return null // Budget search only needs feasibility.
            const empty = previous + left / rate
            if (!shortage) shortage = { amount: left - demand, at: account, time: empty }
            events.push({ time: empty, delta: 0 })
        }
        // Auto sets the last day before a refill aside for the earliest reset.
        // Spend any demand the preferred plan can't cover in reset order.
        let pending = demand
        if (preferred >= 0) {
            const reserved = routing === "auto" ? Math.min(rate, demand) : 0
            pending = reserved + spend(preferred, demand - reserved)
        }
        for (let j = 0; j < accounts.length && pending > 0; j++)
            pending = spend((i + j) % accounts.length, pending)
        left = Math.max(0, left - demand)
        // A discretionary spend today has to fit through every refill.
        spare = Math.min(spare, left)
        if (!account) break
        const unused = balances[i]
        balances[i] = account.capacity
        if (events && !expiry && unused >= 0.05) expiry = { amount: unused, at: account }
        const delta = account.capacity - unused
        left += delta
        if (events) events.push({ time, delta, refill: true })
        previous = time
    }
    return shortage || expiry || { amount: spare, at: accounts[0], spare: true }
}

function pool(provider, rows, recent, routing) {
    const price = sum(rows, a => a.price)
    const members = rows.map(a => ({
        name: a.name, time: a.time, plan: a.plan,
        capacity: a.price * 100 / price,
        left: a.remaining * a.price / price
    }))
    // Find the highest constant daily demand with no gaps, including
    // allowance that would be forfeited if a window reset before we used it.
    const remaining = sum(members, a => a.left)
    let low = 0, high = (remaining + 100) / 7
    for (let i = 0; i < 20; i++) {
        const mid = (low + high) / 2
        if (forecast(members, remaining, mid, routing)) low = mid
        else high = mid
    }
    const demand = recent ? sum(rows, a => a.daily * a.price / price) : even
    const events = []
    const pace = forecast(members, remaining, demand, routing, events)
    return { provider, price, demand, events, safe: low, remaining, at: pace.at,
             gap: pace.time ?? null, delta: Math.round(pace.amount * 10) / 10,
             expiring: pace.amount > 0 && !pace.spare }
}

function signed(delta) {
    return (delta > 0 ? "+" : delta < 0 ? "−" : "") + Math.abs(delta).toFixed(1) + "%"
}

function countdown(days) {
    const minutes = Math.max(1, Math.ceil(days * 1440))
    const hours = Math.floor(minutes / 60)
    if (hours >= 24) return Math.floor(hours/24) + "d " + hours%24 + "h"
    return hours ? hours + "h " + minutes%60 + "m" : minutes + "m"
}

// Show the live credential priority, not just the requested policy. The
// one-minute reconciler and the proxy's cooldowns can override the default.
function preference(report, now) {
    if (!report || now - report.checked > 900) return "Waiting for Claude usage"
    const accounts = report.accounts.filter(a => a.provider === "Claude")
    if (!accounts.length || accounts.some(a => a.unavailable || a.limits.weekly.reset <= now))
        return "Claude preference unavailable"
    function blocked(a) {
        if (a.limits.weekly.used >= 100) return "weekly limit"
        const session = a.limits.session
        if (session && session.reset > now && session.used >= 100) return "5h limit"
        return a.cooling ? "unavailable" : ""
    }
    const available = accounts.filter(a => !blocked(a)).sort((a,b) =>
        b.priority - a.priority || a.limits.weekly.reset - b.limits.weekly.reset)
    if (!available.length) return "No Claude account available"
    const first = available[0], other = accounts.find(a => a !== first)
    const name = a => a.name[0].toUpperCase() + a.name.slice(1)
    let reason
    if (!other) reason = "only active account"
    else if (blocked(other)) reason = name(other) + " " + blocked(other)
    else if (first.priority === other.priority) {
        if (first.limits.weekly.reset === other.limits.weekly.reset) return "Equal priority · rotating"
        reason = "earliest reset"
    } else if (report.routing === "auto" && first.plan === "Ultra" &&
               first.limits.weekly.reset <= now + day && first.limits.weekly.reset < other.limits.weekly.reset)
        reason = "resets in " + countdown((first.limits.weekly.reset - now) / day)
    else reason = first.plan + " first"
    return name(first) + "  ·  " + reason
}

function exhaustion(row, checked) {
    if (row.remaining <= 0) return "Weekly limit reached"
    if (typeof row.daily !== "number") return "Learning usage"
    if (!row.daily) return "No recent spend"
    const empty = checked + day * row.remaining / row.daily
    return empty < row.limits.weekly.reset ? empty : "Lasts to reset"
}

function tokens(n) {
    if (n < 1000) return String(n)
    return n >= 1e6 ? (n / 1e6).toFixed(1) + "M" : (n / 1000).toFixed(1) + "k"
}

function deadline(p) {
    if (!p.at) return "Next 7 days"
    const time = countdown(p.at.time)
    const account = p.at.name === "ChatGPT" ? "" : p.at.name[0].toUpperCase() + p.at.name.slice(1) + " "
    return account ? account + "resets in " + time : "Resets in " + time
}

function summary(data, filter, now, recent) {
    if (!data) return { error: "Reading subscriptions…" }
    const accounts = data.accounts.filter(a => filter === "All" || a.provider === filter)
    if (!accounts.length) return { error: "No linked subscriptions" }
    if (now - data.checked > 900) return { error: "Usage data is stale" }
    const missing = accounts.filter(a => a.unavailable)
    if (missing.length) return { error: "Quota unavailable · " + missing.map(a => a.name).join(", ") }
    const rows = accounts.map(a => Object.assign({}, a, {
        time: Math.min(7, (a.limits.weekly.reset - now) / day),
        remaining: 100 - a.limits.weekly.used
    })).sort((a,b) => a.time - b.time)
    if (rows[0].time <= 0) return { error: "Reset reached · refresh usage" }
    const pools = []
    const measured = rows.every(a => typeof a.daily === "number")
    // Each subscription gets its own full-week baseline. The pooled figure
    // above the chart also accounts for switching at staggered refills.
    for (const row of rows) {
        const rate = recent && measured ? row.daily : even
        row.delta = Math.round((row.remaining - row.time * rate) * 10) / 10
        row.exhaustion = exhaustion(row, data.checked)
    }
    for (const provider of ["Claude", "OpenAI"]) {
        const group = rows.filter(a => a.provider === provider)
        const routing = provider === "Claude" ? (data.routing || "auto") : "soonest-reset"
        if (group.length) pools.push(pool(provider, group, recent && measured, routing))
    }
    const total = sum(rows, a => a.price)
    const remaining = sum(pools, p => p.remaining * p.price / total)
    const events = [{ time: 7, delta: 0 }]
    let rate = 0
    for (const p of pools) {
        const share = p.price / total
        const daily = p.demand * share
        rate += daily
        for (const event of p.events)
            events.push({ time: event.time, delta: event.delta * share, provider: p.provider,
                          empty: !event.refill, rate: daily })
    }
    events.sort((a,b) => a.time - b.time)
    let time = 0, left = remaining, refill = 0
    const points = [{ time: 0, left }]
    const paused = {}
    for (const event of events) {
        left = Math.max(0, left - rate * (event.time - time))
        time = event.time
        points.push({ time, left })
        if (!event.provider) continue
        if (event.empty) {
            paused[event.provider] = event.rate
            rate -= event.rate
        } else {
            rate += paused[event.provider] || 0
            paused[event.provider] = 0
            left += event.delta
            points.push({ time, left, refill: ++refill, provider: event.provider })
        }
    }
    return { accounts: rows, pools, remaining, measured, points }
}

function paceLabel(p) {
    if (!p.delta) return "On pace"
    return Math.abs(p.delta).toFixed(1) + "% " +
        (p.delta < 0 ? "short" : p.expiring ? "expiring" : "spare")
}

function grant(record, now) {
    if (!record || record.provider !== "claudeplatform" || !record.usage) return ""
    const usage = record.usage
    const checked = Date.parse(usage.updatedAt)
    if (!isFinite(checked) || checked > now + 300000 ||
        Math.floor(checked / 86400000) !== Math.floor(now / 86400000) ||
        !usage.providerCost || usage.providerCost.currencyCode !== "USD") return ""
    // Primary is the promotional tranche. Never use the prepaid balance.
    const text = usage.primary && usage.primary.resetDescription
    return text && /^\$[\d,.]+ of \$[\d,.]+ left/.test(text) ? text : ""
}

// CodexBar reports the UTC expiry but not the issue date. Compare the
// balance with even spending over the preceding calendar month.
function grantPace(credit, now) {
    const match = /^\$([\d,.]+) of \$([\d,.]+) left · Expires (\w{3}) (\d{1,2})(?:, (\d{4}))? \(UTC\)$/.exec(credit)
    if (!match) return null
    const left = Number(match[1].replace(/,/g, ""))
    const total = Number(match[2].replace(/,/g, ""))
    const month = "Jan Feb Mar Apr May Jun Jul Aug Sep Oct Nov Dec".split(" ").indexOf(match[3])
    const date = Number(match[4])
    const year = match[5] ? Number(match[5]) : new Date(now).getUTCFullYear()
    const end = Date.UTC(year, month, date)
    const lastDay = new Date(Date.UTC(year, month, 0)).getUTCDate()
    const start = Date.UTC(year, month - 1, Math.min(date, lastDay))
    if (!(total > 0 && left >= 0 && left <= total) || month < 0 ||
        new Date(end).getUTCDate() !== date || now < start || now >= end) return null
    return {
        delta: Math.round(1000 * (left / total - (end - now) / (end - start))) / 10,
        daily: left * day * 1000 / (end - now)
    }
}

// About how many Opus reviews the grant credit covers. Each is priced at what 90% of recent grant Opus turns
// stayed within, the amount the anthropic-grant-fallback OpenCode plugin holds back for each turn before it
// moves turns to the subscription.
function grantReviews(credit, costs) {
    const left = /^\$([\d,.]+) of/.exec(credit)
    const sorted = (costs || []).filter(cost => typeof cost === "number" && cost > 0).sort((a, b) => a - b)
    if (!left || !sorted.length) return ""
    const reviews = Math.floor(Number(left[1].replace(/,/g, "")) / sorted[Math.ceil(sorted.length * 90 / 100) - 1])
    return "≈" + reviews + (reviews === 1 ? " Opus review" : " Opus reviews")
}
