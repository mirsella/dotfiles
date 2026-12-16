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
    // Max gets 15 minutes (five points) of slack. With no further use,
    // this is the instant its current five-hour window catches up.
    const fastUntil = plan === "Max" && session && session.reset <= checked + 18060
        && session.used > 5 && session.used < 100
        ? session.reset - (105 - session.used) * 180 : 0
    const details = []
    if (left && session && session.reset > now)
        details.push("5h: " + (100 - session.used).toFixed(0) + "% left")
    for (const model in a.limits.scoped) {
        const w = a.limits.scoped[model]
        if (left && w.reset > now && w.used > 0)
            details.push(model + ": " + (100 - w.used).toFixed(0) + "% left")
    }
    return { plan, price: a.price, left, delta, reset: week.reset, points, source: a,
             blocked: session && session.used >= 100 ? session.reset : 0, fastUntil,
             empty: left === 0 ? checked : null, risk: false, details: details.join("   ·   ") }
}

function rate(a, t) {
    // A continuously capped account has a cycle average but no observed
    // demand. Adding it to the active plan would count the same work twice.
    if (a.observedActive === false) return 0
    const date = new Date(t * 1000)
    const weekend = date.getDay() === 0 || date.getDay() === 6
    const hours = weekend && a.weekend ? a.weekend : a.hourly
    return (hours ? hours[date.getHours()] : a.daily / 24) / 3600
}

// Build one demand schedule for all the what-if runs. Background consumption
// stays with its account; the movable part is in price-weighted quota units.
function schedule(plans, checked, end) {
    // A newly refilled account can have only a few hours of usage while
    // its sibling already includes the same workload before the switch.
    // Count that partial day in proportion to the hours actually observed.
    const coverage = plans.map(p => Math.min(day, p.source.sampleSeconds ?? day))
    const longest = Math.max(...coverage)
    const times = new Set([checked, end])
    for (let t = (Math.floor(checked / 3600) + 1) * 3600; t < end; t += 3600)
        times.add(t)
    for (const p of plans)
        for (const t of [p.reset, p.reset - 3600, p.reset - day, p.blocked, p.fastUntil])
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
            const split = p.source.split
            const share = split ? split.mine / (split.mine + split.other) : 1
            mine += r * share * p.price
            return r * (1 - share)
        })
        if (t < target) reserve += rate(plans[0].source, t) * (until - t)
        const even = 100 * (target - t) / (7 * day - 3600)
        steps.push({t, until, mine, other, even, demand: reserve, reserve: Math.max(even, reserve) + 2})
    }
    return steps.reverse()
}

// Same new-chat policy as max_priority. The gateway still owns live cooldowns
// and existing chat affinity, neither of which has a known future duration.
function route(plans, left, mode, step, t) {
    const available = i => left[i] > 0 && plans[i].blocked <= t
    if (plans.length === 1 || !available(1)) return available(0) ? 0 : -1
    if (!available(0)) return 1
    const reset = p => p.reset > t ? p.reset : p.reset + 7 * day
    const ultra = reset(plans[0])
    if (mode === "max-first") return 1
    if (mode === "ultra-first") return 0
    if (mode === "soonest-reset") return ultra < reset(plans[1]) ? 0 : 1
    const surplus = left[0] > step.reserve
    return ultra - t <= 3600 || (surplus && (ultra - t <= day || t < plans[1].fastUntil)) ? 0 : 1
}

function simulate(plans, mode, steps, fraction, record) {
    const left = plans.map(p => p.left)
    let downtime = 0
    let short = false
    for (const step of steps) {
        // A plan may run out partway through the hour. Route the remainder
        // immediately, and keep both sides of each refill at the same time.
        let t = step.t
        while (t < step.until) {
            const dest = route(plans, left, mode, step, t)
            const rates = step.other.map((r,i) => r + (dest === i ? step.mine * fraction / plans[i].price : 0))
            const zero = left.map((v,i) => v && rates[i] ? t + v / rates[i] : Infinity)
            const next = Math.min(step.until, ...zero)
            if (left.every(v => v === 0)) {
                downtime += next - t
                if (downtime > 1) short = true
            }
            for (let i = 0; i < plans.length; ++i) {
                const p = plans[i]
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
            t = next
        }
    }
    return { downtime, short }
}

function forecast(row, mode, checked, end) {
    const plans = row.plans
    // A just-refilled plan doesn't have an hourly profile yet. Its sibling
    // can still supply the demand that will be routed onto the fresh balance.
    if (plans.every(p => p.source.daily == null) && plans.some(p => p.left)) return
    const steps = schedule(plans, checked, end)
    if (plans.length === 2) row.autoTarget = steps[0]
    const result = simulate(plans, mode, steps, 1, true)
    row.downtime = result.downtime
    for (const p of plans)
        p.risk = p.empty !== null && p.empty < p.reset - (p.plan === "Ultra" ? 3601 : 1)
    if (!result.short || plans.every(p => !p.left) || simulate(plans, mode, steps, 0, false).short) return
    // Smallest whole-percent cut to personal demand that avoids running out.
    let lo = 0, hi = 100
    while (hi - lo > 1) {
        const cut = Math.floor((lo + hi) / 2)
        if (simulate(plans, mode, steps, 1 - cut / 100, false).short) lo = cut
        else hi = cut
    }
    row.cut = hi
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

// Reflect the local gateway's live priorities and cooldowns, not just the policy.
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
