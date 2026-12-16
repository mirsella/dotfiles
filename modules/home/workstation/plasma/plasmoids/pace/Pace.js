const day = 86400
const routes = [
    { id: "auto", label: "Auto" },
    { id: "soonest-reset", label: "Soonest reset" },
    { id: "max-first", label: "Max first" },
    { id: "ultra-first", label: "Ultra first" }
]

// The signed balance is strictly linear in elapsed time. Only the dashed
// forecast sees history; even a very quiet forecast cannot erase a deficit.
function account(a, checked, now, start) {
    const week = a.limits && a.limits.weekly
    const plan = a.plan || a.name
    if (!week || a.unavailable || week.reset <= now)
        return { plan, missing: true }
    const left = 100 - week.used
    const delta = left - 100 * (week.reset - checked) / (7 * day)
    const trace = (a.trace || []).filter(p => p[0] < checked)
    trace.push([checked, left])
    // Providers can round a fresh reset up by a minute. Always keep the
    // measured point as the forecast origin, even then.
    const first = Math.min(checked, start)
    const points = trace.filter(p => p[0] >= first)
    if (trace[0][0] < first && points[0][0] > first)
        points.unshift([first, valueAt(trace, first)])
    const session = a.limits.session
    const details = []
    if (left && session && session.reset > now)
        details.push("5h: " + (100 - session.used).toFixed(0) + "% left")
    for (const model in a.limits.scoped) {
        const w = a.limits.scoped[model]
        if (left && w.reset > now && w.used > 0)
            details.push(model + ": " + (100 - w.used).toFixed(0) + "% left")
    }
    return { plan, price: a.price, left, delta, reset: week.reset, points, source: a,
             empty: left === 0 ? checked : null, risk: false, details: details.join("   ·   ") }
}

function personalShare(split) {
    return split && split.mine + split.other > 0 ? split.mine / (split.mine + split.other) : null
}

function usageSplit(split) {
    const share = personalShare(split)
    if (share === null) return "—"
    const mine = Math.round(100 * share)
    return "≈" + mine + "% / " + (100 - mine) + "%"
}

function rate(a, t) {
    // A continuously capped account has a cycle average but no observed
    // demand. Adding it to the active plan would count the same work twice.
    if (a.observedActive === false) return 0
    const date = new Date(t * 1000)
    const weekend = date.getDay() === 0 || date.getDay() === 6
    const hours = weekend && a.weekend ? a.weekend : a.hourly
    return (hours ? hours[date.getHours()] : (a.daily ?? 0) / 24) / 3600
}

// Build one demand schedule for all the what-if runs. Background consumption
// stays with its account; the movable part is in price-weighted quota units.
function schedule(plans, checked, end) {
    // A newly refilled account can have only a few hours of usage while
    // its sibling already includes the same workload before the switch.
    // Count that partial day in proportion to the hours actually observed.
    const coverage = plans.map(p => Math.min(day, p.source.sampleSeconds ?? day))
    const longest = Math.max(1, ...coverage)
    const shares = plans.map(p => personalShare(p.source.split) ?? 1)
    const times = new Set([checked, end])
    const interval = plans.length === 2 ? 600 : 3600
    for (let t = (Math.floor(checked / interval) + 1) * interval; t < end; t += interval)
        times.add(t)
    for (const p of plans)
        for (const t of [p.reset, p.reset - 3600, p.reset - day])
            if (checked < t && t < end) times.add(t)
    const boundaries = Array.from(times).sort((a,b) => a - b)
    const steps = []
    let reserve = 0
    // Include the rest of the new week when Ultra resets before Max.
    const reset = plans[0].reset
    for (let t = end; plans.length === 2 && end > reset && t < reset + 7 * day - 3600;) {
        const next = Math.min(reset + 7 * day - 3600, (Math.floor(t / 3600) + 1) * 3600)
        reserve += rate(plans[0].source, t) * (next - t)
        t = next
    }
    for (let i = boundaries.length - 2; i >= 0; --i) {
        const t = boundaries[i], until = boundaries[i + 1]
        if (until === reset) reserve = 0
        const target = reset + (t >= reset ? 7 * day : 0) - 3600
        let mine = 0
        const other = plans.map((p, i) => {
            const r = rate(p.source, t) * coverage[i] / longest
            const share = shares[i]
            mine += r * share * p.price
            return r * (1 - share)
        })
        if (t < target) reserve += rate(plans[0].source, t) * (until - t)
        const even = 100 * (target - t) / (7 * day - 3600)
        steps.push({t, until, mine, other, even, demand: reserve, reserve: Math.max(even, reserve) + 2})
    }
    return steps.reverse()
}

// Both plans are available. Apply the gateway's new-chat policy to the
// projected balances and Max window, not today's credential priorities.
function route(plans, left, mode, step, t, max) {
    const reset = p => p.reset > t ? p.reset : p.reset + 7 * day
    const ultra = reset(plans[0])
    if (mode === "max-first") return 1
    if (mode === "ultra-first") return 0
    if (mode === "soonest-reset") return ultra < reset(plans[1]) ? 0 : 1
    const surplus = left[0] > step.reserve
    const fast = max.used > 5 + Math.max(0, 100 - (max.reset - t) / 180)
    return ultra - t <= 3600 || (surplus && (ultra - t <= day || fast)) ? 0 : 1
}

function routeAt(row, t) {
    if (!row.routes || t < row.routes[0][0] || t >= row.points[row.points.length - 1][0]) return ""
    for (let i = row.routes.length - 1; i >= 0; --i) {
        const [start, dest] = row.routes[i]
        if (start <= t) return dest < 0 ? "Limited" : row.plans[dest].plan
    }
}

function simulate(plans, mode, steps, fraction, record) {
    const left = plans.map(p => p.left)
    const paired = plans.length === 2
    const windows = plans.map(p => {
        const s = p.source.limits.session
        const current = s && s.reset > steps[0].t && s.reset <= steps[0].t + 18060
        return {used: current ? s.used : 0, reset: current ? s.reset : 0,
                cost: paired ? p.source.sessionCost || 0 : 0}
    })
    const routes = []
    // Recent successful calls are evidence of ongoing chats, not of their
    // individual cache sizes. Shift the mix over one hour after a change.
    const [ultra, max] = plans.map(p => p.source.recentRequests || 0)
    let ultraShare = paired && ultra + max > 0 ? ultra / (ultra + max) : null
    let downtime = 0
    let short = false
    for (const step of steps) {
        // A plan may run out partway through the hour. Route the remainder
        // immediately, and keep both sides of each refill at the same time.
        let t = step.t
        while (t < step.until) {
            let until = step.until
            for (const w of windows) {
                if (w.reset <= t) w.reset = w.used = 0
                else until = Math.min(until, w.reset)
            }
            const ready = left.map((balance, i) => balance > 0 && windows[i].used < 100)
            const both = paired && ready[0] && ready[1]
            const dest = both ? route(plans, left, mode, step, t, windows[1])
                : ready.indexOf(true)
            if (record && paired && (!routes.length || routes[routes.length - 1][1] !== dest))
                routes.push([t, dest])
            const target = dest === 0 ? 1 : 0
            if (dest < 0) ultraShare = null
            else if (!both || ultraShare === null) ultraShare = target
            const rates = step.other.map((r,i) => {
                if (!ready[i]) return 0
                const share = i === 0 ? ultraShare : 1 - ultraShare
                return r + step.mine * fraction * share / plans[i].price
            })
            const zero = left.map((v,i) => v && rates[i] ? t + v / rates[i] : Infinity)
            const cap = windows.map((w,i) => {
                if (!w.cost || !rates[i]) return Infinity
                if (!w.reset) w.reset = t + 18000
                return t + (100 - w.used) / (rates[i] * w.cost)
            })
            const next = Math.min(until, ...zero, ...cap)
            if (both) {
                const change = (next - t) / 3600
                ultraShare += Math.max(-change, Math.min(change, target - ultraShare))
            }
            if (dest < 0) {
                downtime += next - t
                if (downtime > 1) short = true
            }
            for (let i = 0; i < plans.length; ++i) {
                const p = plans[i]
                const w = windows[i]
                w.used = cap[i] <= next ? 100 : w.used + rates[i] * w.cost * (next - t)
                left[i] = zero[i] <= next ? 0 : Math.max(0, left[i] - rates[i] * (next - t))
                if (p.plan === "Ultra" && p.left && !left[i] && next < p.reset - 3601) short = true
                if (record) {
                    if (!left[i] && p.empty === null && next < p.reset) p.empty = next
                    p.points.push([next, left[i]])
                }
                if (next === p.reset) {
                    left[i] = 100
                    if (record) p.points.push([next, 100])
                }
            }
            if (short && !record) return { short }
            t = next
        }
    }
    return { downtime, short, routes }
}

function forecast(row, mode, checked, end) {
    const plans = row.plans
    // A just-refilled plan doesn't have an hourly profile yet. Its sibling
    // can still supply the demand that will be routed onto the fresh balance.
    if (plans.every(p => p.source.daily == null) && plans.some(p => p.left)) return
    const steps = schedule(plans, checked, end)
    if (plans.length === 2) row.autoTarget = steps[0]
    const result = simulate(plans, mode, steps, 1, true)
    if (result.routes.length) row.routes = result.routes
    row.downtime = result.downtime
    for (const p of plans)
        p.risk = p.empty !== null && p.empty < p.reset - (p.plan === "Ultra" ? 3601 : 1)
    if (!result.short || plans.every(p => !p.left) || !steps.some(s => s.mine > 0)) return
    // A larger cut can change which plan hits a five-hour cap first, so
    // successful cuts aren't necessarily contiguous. Try the smallest first.
    for (let cut = 1; cut <= 100; ++cut) {
        if (!simulate(plans, mode, steps, 1 - cut / 100, false).short) {
            row.cut = cut
            return
        }
    }
}

function autoValues(rows, now) {
    const row = rows.find(r => r.label === "Claude")
    const target = row && row.autoTarget
    if (!target || row.plans[0].reset <= now + 3600) return ""
    const forecast = row.plans[0].source.hourly ? percent(target.demand) : "—"
    return "Now:   Forecast " + forecast + "     Even pace " + percent(target.even) +
        "     Reserve " + percent(target.reserve)
}

// Interpolate only inside the recorded or projected range. At a vertical
// step the cursor shows the replenished balance, unless drawing the left edge.
function valueAt(points, t, before = false) {
    if (t < points[0][0] || t > points[points.length - 1][0]) return null
    let lo = 0, hi = points.length
    while (lo < hi) {
        const mid = (lo + hi) >> 1
        if (points[mid][0] <= t) lo = mid + 1
        else hi = mid
    }
    const a = points[lo - 1]
    if (a[0] === t) {
        const prev = points[lo - 2]
        return before && prev && prev[0] === t ? prev[1] : a[1]
    }
    const b = points[lo]
    return a[1] + (b[1] - a[1]) * (t - a[0]) / (b[0] - a[0])
}

function provider(label, plans, mode, checked, end) {
    if (plans.some(p => p.missing)) return { label, plans, missing: true }
    const reset = Math.min(...plans.map(p => p.reset))
    const row = {label, plans, reset}
    forecast(row, mode, checked, end)
    // Chart units: a full Ultra or OpenAI is 100, a full Max is 50.
    // Keep individual meters and the balance cards in their own percentages.
    const capacity = p => p.plan === "Max" ? 0.5 : 1
    if (plans.length === 1) {
        const { left, delta, points } = plans[0]
        const scale = capacity(plans[0])
        return Object.assign(row, { left, delta, points: scale === 1 ? points : points.map(([t,v]) => [t, v * scale]) })
    }
    // Price is a proxy for capacity. Do not mix the two providers or
    // silently change the denominator when a meter is unavailable.
    const total = plans.reduce((sum, p) => sum + p.price, 0)
    if (!plans.every(p => p.price > 0)) throw new Error("Missing weekly plan weight")
    const weighted = f => plans.reduce((sum, p) => sum + p.price * f(p), 0) / total
    const start = Math.max(...plans.map(p => p.points[0][0]))
    const last = Math.min(...plans.map(p => p.points[p.points.length - 1][0]))
    const times = new Set()
    for (const p of plans)
        for (const [t] of p.points)
            if (t >= start && t <= last) times.add(t)
    const points = []
    const amount = (t, before) => plans.reduce((sum, p) => sum + capacity(p) * valueAt(p.points, t, before), 0)
    for (const t of Array.from(times).sort((a,b) => a - b)) {
        if (plans.some(p => p.reset === t)) points.push([t, amount(t, true)])
        points.push([t, amount(t, false)])
    }
    return Object.assign(row, { left: weighted(p => p.left), delta: weighted(p => p.delta), points })
}

function summary(report, now) {
    if (!report) return { error: "Reading subscriptions…" }
    if (now - report.checked > 900) return { error: "Usage data is stale" }
    if (!report.accounts.length) return { error: "No linked subscriptions" }
    const valid = report.accounts.filter(a => !a.unavailable && a.limits && a.limits.weekly)
    const end = Math.max(now, ...valid.map(a => a.limits.weekly.reset))
    const start = end - 7 * day
    const rows = []
    for (const label of ["Claude", "OpenAI"]) {
        const plans = report.accounts.filter(a => a.provider === label)
            .map(a => account(a, report.checked, now, start))
            .sort((a,b) => Number(b.plan === "Ultra") - Number(a.plan === "Ultra"))
        if (plans.length) rows.push(provider(label, plans, report.routing, report.checked, end))
    }
    return { rows, checked: report.checked, start, end }
}

// Reflect the selected gateway's live priorities and cooldowns.
function preference(report, now) {
    if (!report || now - report.checked > 900) return "—"
    const accounts = report.accounts.filter(a => a.provider === "Claude")
    if (accounts.some(a => a.unavailable || a.limits.weekly.reset <= now)) return "—"
    const ready = accounts.filter(a => {
        const s = a.limits.session
        return !a.cooling && a.limits.weekly.used < 100 && !(s && s.reset > now && s.used >= 100)
    }).sort((a,b) => b.priority - a.priority || a.limits.weekly.reset - b.limits.weekly.reset)
    if (!ready.length) return "—"
    if (ready.length > 1 && ready[0].priority === ready[1].priority &&
            ready[0].limits.weekly.reset === ready[1].limits.weekly.reset) return "Rotating"
    return ready[0].plan || ready[0].name
}

function percent(value) {
    if (value == null) return "—"
    return value > 0 && value < 0.1 ? "<0.1%" : Number(value.toFixed(1)) + "%"
}

function signed(delta) {
    delta = Math.round(delta * 10) / 10
    return (delta > 0 ? "+" : delta < 0 ? "−" : "") + Math.abs(delta).toFixed(1) + "%"
}

function duration(seconds) {
    const minutes = Math.max(0, Math.round(seconds / 60))
    const hours = Math.floor(minutes / 60)
    if (hours >= 24) return Math.floor(hours / 24) + "d " + hours % 24 + "h"
    if (hours) return hours + "h " + minutes % 60 + "m"
    return minutes ? minutes + "m" : "<1m"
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

function grantReviews(credit, costs) {
    const left = /^\$([\d,.]+) of/.exec(credit)
    const sorted = (costs || []).filter(cost => typeof cost === "number" && cost > 0).sort((a, b) => a - b)
    if (!left || !sorted.length) return ""
    const reviews = Math.floor(Number(left[1].replace(/,/g, "")) / sorted[Math.ceil(sorted.length * 90 / 100) - 1])
    return "≈" + reviews + (reviews === 1 ? " Opus review" : " Opus reviews")
}
