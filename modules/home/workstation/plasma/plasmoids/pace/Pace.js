const day = 86400
// Match PACED_LEAD. Never shift the actual refill or the bridge to it.
const pacedLead = 15 * 60
const pacedWeek = 7 * day - pacedLead
// Match ULTRA_RESERVE.
const ultraReserve = 4
// Longest wait without a usable plan that the cut estimate accepts.
const maxWait = 3600
const fiveHours = 5 * 3600
const routes = [
    { id: "paced-reset", label: "Paced reset" },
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
    // OpenAI's meter only has whole percents. Pace estimates the decimal.
    const left = 100 - (a.estimated ?? week.used)
    const banked = (a.limits.banked || []).filter(b => b.ends > now)
    // Match Limits::refill. A banked reset gets used just before it expires,
    // and the week still resets on its own day afterwards.
    const early = banked.find(b => b.weekly && b.ends < week.reset)
    const refills = early ? [early.ends, week.reset] : [week.reset]
    const target = refills[0] - pacedLead
    const span = Math.max(1, pacedWeek + refills[0] - week.reset)
    const delta = left - 100 * Math.max(0, target - checked) / span
    const trace = (a.trace || []).filter(p => p[0] < checked)
    trace.push([checked, left])
    // Providers can round a fresh reset up by a minute. Always keep the
    // measured point as the forecast origin, even then.
    const first = Math.min(checked, start)
    const points = trace.filter(p => p[0] >= first)
    if (trace[0][0] < first && points[0][0] > first)
        points.unshift([first, valueAt(trace, first)])
    const s = a.limits.session
    // Pace the five-hour window like the week: a linear allowance to its reset.
    // The next window only starts with a message, so until then all of it is left.
    const session = !left ? null : s && s.reset > now ? {
        left: 100 - s.used, reset: s.reset,
        delta: 100 - s.used - 100 * Math.min(fiveHours, Math.max(0, s.reset - checked)) / fiveHours
    } : s || a.limits.idle ? { left: 100, reset: null, delta: 0 } : null
    const details = []
    for (const model in a.limits.scoped) {
        const w = a.limits.scoped[model]
        if (left && w.reset > now && w.used > 0)
            details.push(model + ": " + percent(100 - w.used) + " left")
    }
    return { plan, price: a.price, left, delta, reset: week.reset, refills, target, span, points, source: a,
             empty: left === 0 ? checked : null, risk: false, session, banked, details: details.join("   ·   ") }
}

function refillAfter(p, t) {
    return p.refills.find(r => r > t) ?? p.reset + 7 * day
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

function directUsage(split) {
    const devices = ["main", "laptop"]
    const counts = (split.direct || []).map((n, i) => n == null ? "" : devices[i] + " " + n).filter(Boolean)
    return counts.length ? "\nDirect Sleev calls in sample: " + counts.join(" · ") : ""
}

function weeklyTiming(plan, stamp) {
    if (!plan?.target) return ""
    const lines = [(plan.refills.length > 1 ? "Target before the banked reset: " : "Weekly target: ") + stamp(plan.target)]
    const weekly = plan.source.accuracy?.weekly
    const last = weekly?.last
    if (!last) return lines[0] + "\nCollecting the first weekly comparison."
    const offset = s => s === 0 ? "on time" : duration(Math.abs(s)) + (s < 0 ? " early" : " late")
    if (last.firstEmpty == null) {
        lines.push("Last reading: " + percent(last.remaining) + " left at " + stamp(last.lastAvailable))
    } else if (last.targetError == null) {
        lines.push("Already empty or missing readings. Timing unknown.")
    } else {
        lines.push("First seen empty: " + stamp(last.firstEmpty) + " (" + offset(last.targetError) + " vs " + stamp(last.target) + ")")
        lines.push("Last available: " + stamp(last.lastAvailable))
    }
    if (last.forecast) {
        const predicted = last.forecast.empty
        lines.push("Day-ahead forecast: " + (predicted == null ? "lasts to reset" : stamp(predicted)) +
                   (last.forecastError == null ? "" : " (actual " + offset(last.forecastError) + ")"))
    }
    if (weekly.p80 != null)
        lines.push("Day-ahead error (80th percentile): " + duration(weekly.p80) + " · " + weekly.checks + " weeks")
    return lines.join("\n")
}

function bankedResets(banked, stamp) {
    return banked.map(b => b.left + "× " + b.label + "\nUse before " + stamp(b.ends)).join("\n") +
        "\nIn Claude: Settings > Usage"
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

function usage(a, t, end) {
    let total = 0
    while (t < end) {
        const next = Math.min(end, (Math.floor(t / 3600) + 1) * 3600)
        total += rate(a, t) * (next - t)
        t = next
    }
    return total
}

// Integrate each local hour once, including the next cycle when a reset is
// inside the chart. The paired cut search reuses these totals at every step.
function totals(profile, checked, end) {
    const first = Math.floor(checked / 3600)
    const values = [0]
    for (let h = first; h <= Math.ceil(end / 3600); ++h)
        values.push(values[h - first] + profile[new Date(h * 3600000).getHours()])
    function at(t) {
        const x = t / 3600 - first
        const i = Math.floor(x)
        return values[i] + (values[i + 1] - values[i]) * (x - i)
    }
    return (a, b) => b > a ? at(b) - at(a) : 0
}

// Integrate the same hour-long linear decay as Workload::demand. Only
// project the excess above normal demand, never a second copy of the week.
function surge(extra, observed, a, b) {
    if (!(extra > 0) || b <= a) return 0
    const remaining = t => Math.max(0, Math.min(1, (observed + 3600 - t) / 3600)) ** 2
    return extra * (remaining(a) - remaining(b)) / 2
}

function jointDemand(load, plans, checked, end) {
    const base = totals(load.mine, checked, end + 7 * day)
    const mine = (a, b) => base(a, b) + surge(load.surge, load.observed, a, b)
    const outside = totals(load.external, checked, end + 7 * day)
    const fixed = load.fixed_max ? totals(load.fixed_max, checked, end + 7 * day) : () => 0
    const maxDemand = (a, b) => mine(a, b) / load.ratio + fixed(a, b)
    return (t, target) => {
        const max = refillAfter(plans[1], t)
        const firstReset = Math.min(max, target + pacedLead)
        const burst = load.burst * Math.max(0, Math.min(1, (load.until - t) / 3600))
        return {
            mine: mine(t, target), later: mine(max, target), outside: outside(t, target) + burst,
            incoming: mine(t, Math.min(t + 3600, target)), ratio: load.ratio, cost: load.cost, burst,
            fixed: fixed(t, target), laterFixed: fixed(max, target),
            maxIncoming: maxDemand(t, Math.min(t + 3600, max - pacedLead)),
            maxMine: mine(t, max - pacedLead) / load.ratio,
            maxFixed: fixed(t, max - pacedLead), maxBridge: maxDemand(t, firstReset),
            bridge: mine(t, firstReset), external: outside(t, firstReset) + burst,
            windowDemand: reset => maxDemand(t, Math.min(reset, firstReset)),
            ultraDemand: reset => {
                const until = Math.min(reset, target + pacedLead)
                return mine(t, until) + outside(t, until) + burst
            }
        }
    }
}

// Keep the same protection as Workload::paced_demand in the controller.
function protectedDemand(j, maxLeft, window, t, target, share) {
    if (t >= target) return 0
    const {mine, later} = j
    const room = left => Math.max(0, left) * j.ratio
    let absorb = Math.min(mine - later, room(maxLeft - (j.fixed - j.laterFixed))) +
                 Math.min(later, room(100 - j.laterFixed))
    if (j.cost > 0) {
        const reset = window.reset || t + 18000
        const allowance = 100 - window.used + Math.max(0, target - reset) / 180
        absorb = Math.min(absorb, room(allowance / j.cost - j.fixed))
    }
    const pinned = target - t <= 3600 ? Math.min(1, (share ?? 1) + (target - t) / 7200) : 1
    return j.outside + Math.max(mine - absorb, j.incoming * pinned)
}

// Match Workload::rescue. A plan behind weekly pace can still help if
// continuing chats would exhaust its partner before its target.
function rescue(j, left, share, max, fast, gap, t, ultra, personal) {
    if (share == null) return null
    const soon = personal <= ultra ? 1 : 0
    for (let src = soon, i = 0; i < 2; ++i, src = 1 - src) {
        const remaining = (src ? personal : ultra) - t
        if (remaining <= pacedLead || remaining > 43200) continue
        if (src === 0) {
            const pinned = share * j.mine
            if (pinned > 0 && pinned + j.outside > left[0] && !fast &&
                left[1] >= 2 + j.maxBridge &&
                (!j.cost || j.windowDemand(max.reset || t + 18000) * j.cost <= 100 - max.used))
                return 1
        } else {
            const pinned = (1 - share) * j.maxMine
            if (pinned > 0 && pinned + j.maxFixed > left[1] && gap >= 2 &&
                left[0] >= 2 + j.bridge + j.external) return 0
        }
    }
    return null
}

// Build one demand schedule for all the what-if runs. Background consumption
// stays with its account; the movable part is in price-weighted quota units.
function schedule(plans, checked, end) {
    // A newly refilled account can have only a few hours of usage while
    // its sibling already includes the same workload before the switch.
    // Count that partial day in proportion to the hours actually observed.
    const coverage = plans.map(p => Math.min(day, p.source.sampleSeconds ?? day))
    const longest = Math.max(1, ...coverage)
    const paired = plans.length === 2
    const shares = plans.map(p => {
        const s = p.source.split
        if (paired && s?.routable != null && s.mine + s.other > 0)
            return s.routable / (s.mine + s.other)
        return personalShare(s) ?? 1
    })
    // Of the load fixed to this login, only my native calls respond to a cut.
    const nativeShare = plans.map(p => {
        const s = p.source.split
        const native = paired && s?.routable != null ? s.mine - s.routable : 0
        return native > 0 ? native / (native + s.other) : 0
    })
    const interval = paired || plans[0].source.activeSessions ? 600 : 3600
    const times = [checked, end]
    for (const p of plans)
        for (const r of p.refills)
            for (const t of [r, r - pacedLead, r - 43200, r - day])
                if (checked < t && t < end) times.push(t)
    times.sort((a,b) => a - b)
    const steps = []
    const source = plans[0].source
    const load = paired && source.workload
    const joint = load && jointDemand(load, plans, checked, end)
    const bursts = load ? [[load.surge * plans[0].price, load.observed]] : []
    if (!load) for (const p of plans) {
        const recent = p.source.activeSessions
        if (recent?.hourly > 0) {
            const excess = recent.hourly - rate(p.source, recent.at) * 3600
            if (excess > 0) bursts.push([excess * p.price, recent.at])
        }
    }
    // Include the rest of the new week when Ultra resets before Max.
    const reset = plans[0].reset
    const ultraTarget = reset - pacedLead
    let reserve = paired && !load && end > reset ? usage(source, end, ultraTarget + 7 * day) : 0
    // Work left until the next refill of either plan.
    let bridge = paired && !load ? usage(source, end, Math.min(...plans.map(p => refillAfter(p, end)))) : 0
    // Sample the local-hour profile once, not once per routing decision.
    let hour, mine, other, native, sharedRate
    let until = times.pop()
    while (until > checked) {
        while (times[times.length - 1] === until) times.pop()
        const t = Math.max(times[times.length - 1], (Math.ceil(until / interval) - 1) * interval)
        if (hour !== Math.floor(t / 3600)) {
            hour = Math.floor(t / 3600)
            if (load) {
                const h = new Date(t * 1000).getHours()
                mine = load.mine[h] * plans[0].price / 3600
                other = [load.external[h] / 3600, (load.fixed_max?.[h] ?? 0) / 3600]
            } else {
                mine = 0
                other = plans.map((p, i) => {
                    const demand = rate(p.source, t)
                    if (i === 0) sharedRate = demand
                    const r = demand * coverage[i] / longest
                    mine += r * shares[i] * p.price
                    return r * (1 - shares[i])
                })
            }
            native = other.map((fixed, i) => fixed * nativeShare[i])
        }
        if (plans[0].refills.includes(until)) reserve = 0
        if (plans.some(p => p.refills.includes(until))) bridge = 0
        const target = refillAfter(plans[0], t) - pacedLead
        if (!load && t < target) reserve += sharedRate * (until - t)
        if (!load) bridge += sharedRate * (until - t)
        const jointLoad = joint ? joint(t, target) : null
        let current = mine
        for (const [extra, observed] of bursts)
            current += surge(extra, observed, t, until) / (until - t)
        steps.push({t, until, target, mine: current, other, native, demand: reserve, bridge, jointLoad})
        until = t
    }
    return steps.reverse()
}

// Both plans are available. Apply the gateway's new-chat policy to the
// projected balances and Max window, not today's credential priorities.
function route(plans, left, mode, step, t, max, share) {
    const first = {"max-first": "Max", "ultra-first": "Ultra"}[mode]
    if (first) return Math.max(0, plans.findIndex(p => p.plan === first))
    if (mode === "soonest-reset") {
        // CLIProxy decides this mode itself and only sees the real resets.
        const [u, m] = plans.map(p => p.reset > t ? p.reset : p.reset + 7 * day)
        return u < m ? 0 : 1
    }
    const [ultra, m] = plans.map(p => refillAfter(p, t))
    const [ultraSpan, maxSpan] = plans.map(p => t < p.refills[0] ? p.span : pacedWeek)
    const fast = max.used > 5 + Math.max(0, 100 - (max.reset - t) / 180)
    const j = step.jointLoad
    const a = Math.max(0, step.target - t), b = Math.max(0, m - t - pacedLead)
    const demand = j ? protectedDemand(j, left[1], max, t, step.target, share) : step.demand
    const uGap = left[0] - Math.max(100 * a / ultraSpan, demand) - ultraReserve * Math.min(1, a / 21600)
    const mGap = left[1] - Math.max(100 * b / maxSpan, j ? j.maxIncoming : 0)
    const dest = j && rescue(j, left, share, max, fast, uGap, t, ultra, m)
    if (dest != null) return dest
    // Match paced_reset: while Ultra can carry all the work, spare a Max window
    // in deficit, and otherwise spend Max's balance if it expires first.
    const covers = work => left[0] >= 2 + work
    if (fast && covers(j ? j.ultraDemand(max.reset) : usage(plans[0].source, t, Math.min(max.reset, ultra)))) return 0
    if (m < ultra && covers(j ? j.ultraDemand(m) : step.bridge)) return 1
    if (uGap < 0 && mGap < 0)
        return !j || uGap / Math.max(a, 3600) <= mGap / Math.max(b, 3600) ? 1 : 0
    if (uGap < 0) return 1
    if (mGap < 0) return 0
    return ultra < m ? 0 : 1
}

function routeAt(row, t) {
    if (!row.routes || t < row.routes[0][0] || t >= row.points[row.points.length - 1][0]) return ""
    for (let i = row.routes.length - 1; i >= 0; --i) {
        const [start, dest] = row.routes[i]
        if (start <= t) return dest < 0 ? "Limited" : row.plans[dest].plan
    }
}

// Collapse only straight projected segments. Keep the meter point, slope
// changes (including zero) and both sides of each vertical refill.
function addPoint(points, t, value, checked) {
    const b = points[points.length - 1]
    const a = points[points.length - 2]
    if (a && b[0] > checked && b[0] < t && a[0] < b[0] &&
        Math.abs(b[1] - a[1] - (value - a[1]) * (b[0] - a[0]) / (t - a[0])) < 1e-9)
        points.pop()
    points.push([t, value])
}

function tooLong(wait) {
    return !!wait && wait.end - wait.start > maxWait + 1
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
    const routes = record ? [] : null
    // Recent successful calls are evidence of ongoing chats, not of their
    // individual cache sizes. Shift the mix over one hour after a change.
    const [ultra, max] = plans.map(p => p.source.recentRequests || 0)
    let ultraShare = plans[0].source.workload?.pinned ?? (paired && ultra + max > 0 ? ultra / (ultra + max) : null)
    let downtime = 0, gap = null, wait = null
    const rates = [], zero = [], cap = []
    for (const step of steps) {
        // A plan may run out partway through the hour. Route the remainder
        // immediately, and keep both sides of each refill at the same time.
        let t = step.t
        while (t < step.until) {
            let until = step.until
            for (let i = 0; i < windows.length; ++i) {
                const w = windows[i]
                if (w.reset <= t) {
                    w.reset = w.used = 0
                }
                else until = Math.min(until, w.reset)
            }
            const first = left[0] > 0 && windows[0].used < 100
            const second = paired && left[1] > 0 && windows[1].used < 100
            const both = first && second
            const dest = both ? route(plans, left, mode, step, t, windows[1], ultraShare)
                : first ? 0 : second ? 1 : -1
            if (record && paired && (!routes.length || routes[routes.length - 1][1] !== dest))
                routes.push([t, dest])
            const target = dest === 0 ? 1 : 0
            if (dest < 0) ultraShare = null
            else if (!both || ultraShare === null) ultraShare = target
            let next = until
            for (let i = 0; i < plans.length; ++i) {
                const w = windows[i]
                const share = i === 0 ? ultraShare : 1 - ultraShare
                rates[i] = (i === 0 ? first : second)
                    ? step.other[i] - step.native[i] * (1 - fraction)
                        + step.mine * fraction * share / plans[i].price : 0
                zero[i] = rates[i] ? t + left[i] / rates[i] : Infinity
                cap[i] = Infinity
                if (w.cost && rates[i]) {
                    if (!w.reset) w.reset = t + 18000
                    cap[i] = t + (100 - w.used) / (rates[i] * w.cost)
                }
                next = Math.min(next, zero[i], cap[i])
            }
            if (both) {
                const change = (next - t) / 3600
                ultraShare += Math.max(-change, Math.min(change, target - ultraShare))
            }
            if (dest < 0) {
                downtime += next - t
                // A wait can span several steps. If a plan still has weekly balance,
                // only its five-hour limit is in the way.
                if (gap?.end !== t) gap = { start: t, end: t, capped: left.some(v => v > 0) }
                gap.end = next
                if (!wait || gap.end - gap.start > wait.end - wait.start) wait = gap
            }
            for (let i = 0; i < plans.length; ++i) {
                const p = plans[i]
                const w = windows[i]
                w.used = cap[i] <= next ? 100 : w.used + rates[i] * w.cost * (next - t)
                left[i] = zero[i] <= next ? 0 : Math.max(0, left[i] - rates[i] * (next - t))
                if (record) {
                    if (!left[i] && p.empty === null && next < p.refills[0]) p.empty = next
                    addPoint(p.points, next, left[i], steps[0].t)
                }
                if (p.refills.includes(next)) {
                    left[i] = 100
                    // A banked reset clears the five-hour window too.
                    if (next < p.reset) w.reset = w.used = 0
                    if (record) p.points.push([next, 100])
                }
            }
            // The cut search only needs to know that this run failed.
            if (!record && tooLong(wait)) return { short: true }
            t = next
        }
    }
    return { downtime, wait, short: tooLong(wait), routes }
}

function forecast(row, mode, checked, end) {
    const plans = row.plans
    // A just-refilled plan doesn't have an hourly profile yet. Its sibling
    // can still supply the demand that will be routed onto the fresh balance.
    if (plans.every(p => p.source.daily == null) && plans.some(p => p.left)) return
    const steps = schedule(plans, checked, end)
    const result = simulate(plans, mode, steps, 1, true)
    if (result.routes.length) row.routes = result.routes
    row.downtime = result.downtime
    row.wait = result.wait
    // The second plan can run out early while the first covers it. Nothing
    // replaces the first for its other users.
    for (const p of plans)
        p.risk = p.empty !== null && p.empty < p.target - 1 &&
            (p === plans[0] || result.short)
    if (!result.short) return
    if (!steps.some(s => s.mine > 0 || s.native.some(n => n > 0))) {
        row.cut = null
        return
    }
    // The panel needs the curve, but only the open popup reads the cut.
    // Release the schedule after the first read, even for an infeasible cut.
    let pending = steps, cut
    Object.defineProperty(row, "cut", { get() {
        if (pending) {
            cut = minimumCut(plans, mode, pending) ?? null
            pending = null
        }
        return cut
    }})
}

function minimumCut(plans, mode, steps) {
    // A single subscription has no rerouting and no simulated future
    // five-hour caps. A smaller workload can only delay its depletion.
    if (plans.length === 1) {
        let low = 1, high = 101
        while (low < high) {
            const mid = Math.floor((low + high) / 2)
            if (simulate(plans, mode, steps, 1 - mid / 100, false).short) low = mid + 1
            else high = mid
        }
        return low <= 100 ? low : undefined
    }
    // A larger cut can change which plan hits a five-hour cap first, so
    // successful cuts aren't necessarily contiguous. Try the smallest first.
    for (let cut = 1; cut <= 100; ++cut) {
        if (!simulate(plans, mode, steps, 1 - cut / 100, false).short) return cut
    }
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
    // Chart units: a full Claude plan is half its price (Ultra 100, Max 50),
    // and OpenAI is 100.
    // Keep individual meters and the balance cards in their own percentages.
    const capacity = p => label === "Claude" && p.price > 0 ? p.price / 200 : 1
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
        if (plans.some(p => p.refills.includes(t))) points.push([t, amount(t, true)])
        addPoint(points, t, amount(t, false), checked)
    }
    return Object.assign(row, { left: weighted(p => p.left), delta: weighted(p => p.delta), points })
}

// Clocks update the visible countdown, but an unchanged reading only needs
// a new forecast when a quota window expires or the report goes stale.
function asOf(report, now) {
    if (!report || report.gateway === "Local") return 0
    if (now - report.checked > 900) return report.checked + 901
    let t = report.checked
    for (const a of report.accounts) {
        if (!a.limits) continue
        const banked = (a.limits.banked || []).map(b => ({reset: b.ends}))
        for (const w of [a.limits.weekly, a.limits.session, ...banked, ...Object.values(a.limits.scoped || {})])
            if (w && w.reset <= now && w.reset > t) t = w.reset
    }
    return t
}

// Match comes_first in the controller: the plan without a five-hour limit, then
// the larger one. Its forecast and colours follow this order, not the names.
function byRole(a, b) {
    const windowed = p => Number(!!(p.limits?.session || p.limits?.idle))
    return windowed(a) - windowed(b) || b.price - a.price
}

function summary(report, now) {
    if (!report) return { error: "Loading usage…", loading: true }
    if (report.gateway === "Local") return { local: true, rows: [] }
    if (now - report.checked > 900) return { error: "Usage data is stale", hint: "Waiting for refresh…" }
    if (!report.accounts.length) return { error: "No linked subscriptions" }
    const valid = report.accounts.filter(a => !a.unavailable && a.limits && a.limits.weekly)
    const end = Math.max(now, ...valid.map(a => a.limits.weekly.reset))
    const start = end - 7 * day
    const rows = []
    for (const label of ["Claude", "OpenAI"]) {
        const plans = report.accounts.filter(a => a.provider === label).sort(byRole)
            .map(a => account(a, report.checked, now, start))
        if (plans.length) rows.push(provider(label, plans, report.routing ?? "paced-reset", report.checked, end))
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
    if (value > 0 && value < 0.1) return "<0.1%"
    return (value === 0 || value === 100 ? value : value.toFixed(1)) + "%"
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
    if (!record || !Number.isFinite(record.checkedAt) ||
        record.checkedAt > now + 30000 || now - record.checkedAt >= 6 * 3600000) return ""
    // A fresh reading without a promotion stays visible as an empty grant.
    return record.description || "$0 · No active grant"
}

// The anthropic-grant-fallback plugin's fixed reserve for one Opus turn.
const grantOpusTurn = 2

function grantTurns(grant) {
    if (!Number.isFinite(grant?.free)) return ""
    const turns = Math.floor(grant.free / grantOpusTurn)
    return turns + (turns === 1 ? " Opus turn" : " Opus turns")
}
