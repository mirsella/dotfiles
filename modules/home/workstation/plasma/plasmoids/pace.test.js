const assert = require("node:assert/strict")
const vm = require("node:vm")
const fs = require("node:fs")
const pace = {}
vm.runInNewContext(fs.readFileSync(process.argv[2], "utf8"), pace)

assert.equal(pace.usageSplit({mine: 3.4, other: 1.1}), "≈76% / 24%")
assert.equal(pace.usageSplit({mine: 0, other: 0}), "—")

const now = 1797285600
const day = 86400
function account(plan, used, days, daily) {
    return { name: plan, plan, provider: plan === "ChatGPT" ? "OpenAI" : "Claude",
        price: plan === "Ultra" ? 200 : 100, daily, limits: { weekly: { used, reset: now + days * day } } }
}
const max = { ...account("Max", 100, 2, 15), observedActive: false, native: true, priority: 1 }
const ultra = { ...account("Ultra", 20, 6, 10), priority: 0 }
const openai = account("ChatGPT", 30, 6, 30)
const report = { checked: now, accounts: [max, openai, ultra], routing: "auto" }
const summary = pace.summary(report, now)
const [claude, ai] = summary.rows
const [shared, personal] = claude.plans
const [pro] = ai.plans
assert.equal(summary.rows.length, 2)
assert.equal(summary.end, now + 6 * day)
assert.equal(summary.start, now - day)
// The seven-day window neither stretches a short history nor draws older readings off-axis.
assert.equal(pace.valueAt(ai.points, summary.start), null)
const longTrace = pace.summary({checked: now, accounts: [
    {...openai, trace: [[now - 2 * day, 90]]}
]}, now)
assert.equal(longTrace.rows[0].points[0][0], longTrace.start)
assert.equal(longTrace.rows[0].points[0][1], 80)
assert.equal(claude.left, 160 / 3)
assert.equal(pace.signed(claude.delta), "−13.3%")
assert.equal(shared.left, 80)
assert.equal(pace.signed(shared.delta), "−5.7%")
assert.equal(shared.risk, false)
assert.equal(personal.empty, now)
assert.equal(pace.signed(personal.delta), "−28.6%")
const at = (row, days, before) => pace.valueAt(row.points, now + days * day, before)
const close = (a,b) => assert.ok(Math.abs(a - b) < 1e-6, `${a} vs ${b}`)
close(at(claude, 0), 80)
close(at(ai, 0), 70)
close(at(claude, 2, true), 60)
close(at(claude, 2), 110)
// Max's fallback average isn't additional demand after it refills.
close(at(claude, 3.5), 45 + 50)
close(at(shared, 6, true) * 2 + at(personal, 6, true), 140)
assert.equal(claude.downtime, 0)
assert.equal(ai.downtime, 88 * 3600)
assert.equal(ai.cut, 62)
assert.equal(at(ai, 3), 0)
assert.equal(at(ai, 6, true), 0)
assert.equal(at(ai, 6), 100)
// An earlier refill can run out again before the end of the shared chart.
const early = pace.summary({checked: now, accounts: [ultra, account("ChatGPT", 50, 1, 30)]}, now).rows[1]
assert.equal(early.plans[0].empty, null)
assert.equal(at(early, 5), 0)
close(early.downtime, 40 * 3600)
assert.equal(early.cut, 34)
// Different sampling times: interpolate only where both meters have data.
const recorded = pace.summary({checked: now, accounts: [
    {...ultra, trace: [[now - day, 100]]},
    {...max, trace: [[now - day / 2, 30]]}
]}, now).rows[0]
assert.equal(at(recorded, -1), null)
close(at(recorded, -0.5), 105)
close(at(recorded, -0.25), 92.5)
// Neither learned slowdowns nor bursts can change today's signed balance.
const slow = pace.summary({checked: now, accounts: [max, {...ultra, daily: 0}]}, now).rows[0]
assert.equal(slow.delta, claude.delta)
assert.ok(at(slow, 1) > at(claude, 1))
const simultaneous = pace.summary({checked: now, accounts: [max, account("Ultra", 100, 2, 24)]}, now).rows[0]
assert.equal(at(simultaneous, 2, true), 0)
assert.equal(at(simultaneous, 2), 150)
assert.equal(at(simultaneous.plans[1], 2), 100)
assert.equal(at(pace.summary({checked: now, accounts: [max]}, now).rows[0], 2), 50)
assert.equal(simultaneous.points.filter(p => p[0] === now + 2 * day).length, 2)
assert.equal(pro.risk, true)
assert.equal(pace.signed(pro.delta), "−15.7%")
const project = a => pace.summary({checked: now, accounts: [a]}, now).rows[0].plans[0]
assert.equal(pace.signed(project(account("Max", 40, 3.5, 10)).delta), "+10.0%")
assert.equal(pro.empty, now + 56 * 3600)
assert.equal(pace.duration(pro.empty - now), "2d 8h")
assert.equal(pace.summary(report, now + 300).rows[1].plans[0].empty, pro.empty)
assert.equal(project(account("Ultra", 77, 1, 24)).risk, false)
assert.equal(project(account("ChatGPT", 77, 1, 24)).risk, true)
assert.equal(project(account("Ultra", 78, 1, 24)).risk, true)
assert.equal(project(account("Ultra", 98, 1, null)).points.length, 1)
assert.equal(project(account("Ultra", 98, 1, 0)).empty, null)
const hourly = Array(24).fill(0)
hourly[new Date((now + 5 * 3600) * 1000).getHours()] = 12
const burst = project({ ...account("ChatGPT", 94, 1, 12), hourly })
assert.equal(burst.empty, now + 5.5 * 3600)
assert.ok(burst.points.every(p => p[1] >= 0))
const weekend = new Date(now * 1000)
weekend.setDate(weekend.getDate() + (6 - weekend.getDay() + 7) % 7)
const sat = weekend.getTime() / 1000
const quiet = {...openai, weekend: Array(24).fill(0)}
assert.equal(pace.rate(quiet, sat), 0)
assert.ok(pace.rate(quiet, sat - day) > 0)
// With both accounts available Auto shields a depleted Ultra. Other users
// keep spending there; only our 75% moves to Max, at twice the quota rate.
const busy = {...account("Ultra", 80, 3, 24), split: {mine: 3, other: 1}}
const route = (routing, m) => pace.summary({checked: now, routing, accounts: [busy, m]}, now).rows[0]
const fresh = account("Max", 0, 2, 0)
const auto = route("auto", fresh)
const warmup = route("auto", {...account("Max", 0, 7, null), sampleSeconds: null})
close(at(warmup.plans[1], 0.5), 82)
const partialDay = route("auto", {...account("Max", 1, 7 - 1/24, 24), sampleSeconds:3600})
close(at(partialDay.plans[1], 0.5), 80.5)
close(at(auto.plans[0], 0.5), 17)
close(at(auto.plans[1], 0.5), 82)
close(at(route("ultra-first", fresh).plans[0], 0.5), 8)
close(at(route("soonest-reset", fresh).plans[0], 0.5), 17)
assert.equal(auto.downtime, 0)
assert.equal(auto.plans[0].risk, false)
const tiny = route("max-first", account("Max", 99, 2, 0))
close(at(tiny.plans[0], 0.5), 8.5)
close(tiny.downtime, 2 * day - 20.5 * 3600)
assert.ok(tiny.cut > 0)
const blocked = {...fresh, limits: {...fresh.limits, session: {used: 100, reset: now + 3600}}}
close(at(route("auto", blocked).plans[0], 1 / 24), 19)
const bothBlocked = pace.summary({checked: now, routing: "auto", accounts: [blocked,
    {...ultra, limits: {...ultra.limits, session: {used: 100, reset: now + 1500}}}
]}, now).rows[0]
assert.equal(bothBlocked.downtime, 1500)
assert.equal(pace.routeAt(bothBlocked, now), "Limited")
assert.equal(pace.routeAt(bothBlocked, now + 1500), "Ultra")
assert.equal(bothBlocked.cut, undefined)
// At 2h elapsed, 55% used is ten points beyond the 45% threshold.
// The measured window catches up after 30 minutes on Ultra.
const fast = {...fresh, limits: {...fresh.limits, session: {used: 55, reset: now + 3 * 3600}}}
const slack = account("Ultra", 10, 3, 24)
const paired = (u, m) => pace.summary({checked: now, routing: "auto", accounts: [u, m]}, now).rows[0].plans
close(at(paired(slack, fresh)[0], 1 / 24), 90)
const relief = pace.summary({checked: now, routing: "auto", accounts: [slack, fast]}, now).rows[0]
assert.equal(pace.routeAt(relief, now + 1799), "Ultra")
assert.equal(pace.routeAt(relief, now + 1800), "Max")
// New chats move back right away, ongoing ones keep using some Ultra.
assert.ok(at(relief.plans[0], 1 / 24) < 89.5)
assert.ok(at(relief.plans[1], 1 / 24) < 100)
close(at(relief, 1 / 24), 139)
const active = paired({...slack, recentRequests: 20}, {...fresh, recentRequests: 20})
assert.ok(at(active[0], 1 / 24) < 90)
close(at(active[0], 1 / 24), at(active[0], 2 / 24))
// A learned 5h cost makes a working Max run hot before hitting its cap.
const calibrated = {...fresh, sessionCost: 25}
const forecast = (routing, m) => pace.summary({checked: now, routing, accounts: [slack, m]}, now).rows[0]
const paced = forecast("auto", calibrated)
assert.equal(pace.routeAt(paced, now), "Max")
assert.equal(pace.routeAt(paced, now + 1800), "Ultra")
assert.equal(pace.routeAt(paced, now + 5 * 3600), "Max")
const capped = forecast("max-first", calibrated)
assert.equal(pace.routeAt(capped, now + 3600), "Max")
assert.equal(pace.routeAt(capped, now + 2.5 * 3600), "Ultra")
close(at(capped.plans[1], 4 / 24), 96)
assert.equal(pace.routeAt(capped, now + 5 * 3600), "Max")
assert.equal(pace.routeAt(capped, now + 3 * day), "")
close(at(capped, 6 / 24), 134)
assert.equal(capped.delta, paced.delta)
// Auto can avoid downtime at 13–15%, then hit a different limit at 16–26%.
const uneven = [account("Ultra", 85, 39 / 24, 43), account("Max", 32, 29 / 24, 3)]
uneven[0].limits.session = {used: 53, reset: now + 3600}
uneven[1].limits.session = {used: 57, reset: now + 3600}
assert.equal(pace.summary({checked: now, routing: "auto", accounts: [
    {...uneven[0], sessionCost: 18, recentRequests: 8},
    {...uneven[1], sessionCost: 7, recentRequests: 10}
]}, now).rows[0].cut, 13)
assert.equal(pace.routeAt(forecast("auto", fresh), now + 2 * day), "Ultra")
close(at(paired(account("Ultra", 10, 1, 24), fresh)[0], 1 / 24), 89)
close(at(route("auto", fast).plans[0], 0.5), 17)
const outside = {...openai, split: {mine: 0, other: 10}}
assert.equal(pace.summary({checked: now, accounts:[outside]}, now).rows[0].cut, undefined)
assert.ok(pace.summary(report, now + 901).error)
const broken = { ...ultra, unavailable: true }
const partial = pace.summary({checked: now, accounts: [max, broken, openai]}, now)
assert.ok(partial.rows[0].missing)
assert.equal(partial.rows[0].plans[1].left, 0)
assert.equal(partial.rows[1].left, pro.left)
const prefer = (a,b) => pace.preference({checked: now, accounts: [a,b]}, now)
const ready = { ...max, limits: account("Max", 0, 3).limits }
assert.equal(prefer(max, ultra), "Ultra")
assert.equal(prefer(ready, ultra), "Max")
assert.equal(prefer({...ready, cooling: true}, ultra), "Ultra")
assert.equal(prefer({...ready, limits: {...ready.limits, session: {used: 100, reset: now + 30}}}, ultra), "Ultra")
assert.equal(prefer(max, {...ultra, cooling: true}), "—")
assert.equal(prefer(ready, broken), "—")
assert.equal(pace.grant({provider: "claudeplatform", usage: { providerCost: {balance: 100} }}, Date.now()), "")
const credit = "$1,000.00 of $2,000.00 left · Expires Jan 3, 2027 (UTC)"
const costs = Array.from({ length: 30 }, (_, i) => 30 - i)
assert.equal(pace.grantReviews(credit, costs), "≈37 Opus reviews")
assert.equal(pace.grantReviews("$9.00 of $200.00 left", [9, 0]), "≈1 Opus review")
assert.equal(pace.grantReviews(credit, []), "")
assert.equal(pace.grantReviews("", costs), "")
