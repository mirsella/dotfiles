const assert = require("node:assert/strict")
const vm = require("node:vm")
const fs = require("node:fs")
const pace = {}
vm.runInNewContext(fs.readFileSync(process.argv[2], "utf8"), pace)

assert.equal(pace.usageSplit({mine: 3.4, other: 1.1}), "≈76% / 24%")
assert.equal(pace.usageSplit({mine: 0, other: 0}), "—")
assert.deepEqual([null, 0, 0.04, 3, 53.44, 100].map(pace.percent), ["—", "0%", "<0.1%", "3.0%", "53.4%", "100%"])

const now = 1797285600
const day = 86400
function account(plan, used, days, daily) {
    return { name: plan, plan, provider: plan === "ChatGPT" ? "OpenAI" : "Claude",
        price: plan === "Ultra" ? 200 : 100, daily, limits: { weekly: { used, reset: now + days * day } } }
}
const max = { ...account("Max", 100, 2, 15), observedActive: false, native: true, priority: 1 }
const ultra = { ...account("Ultra", 20, 6, 10), priority: 0 }
const openai = account("ChatGPT", 30, 6, 30)
const native = {gateway: "Local", accounts: []}
assert.equal(pace.asOf(native, now), 0)
assert.equal(pace.summary(native, now).local, true)
assert.equal(pace.summary(native, now).rows.length, 0)
const report = { checked: now, accounts: [max, openai, ultra], routing: "paced-reset" }
const summary = pace.summary(report, now)
assert.equal(pace.asOf(report, now + 30), now)
assert.equal(pace.asOf(report, now + 900), now)
assert.ok(pace.summary(report, pace.asOf(report, now + 901)).error)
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
const at = (row, days, before) => pace.valueAt(row.points, now + days * day, before)
const close = (a,b) => assert.ok(Math.abs(a - b) < 1e-6, `${a} vs ${b}`)
assert.equal(claude.left, 160 / 3)
// The estimated decimal replaces a whole-percent meter everywhere.
const decimal = pace.summary({checked: now, accounts: [{...openai, estimated: 29.4}]}, now).rows[0]
assert.equal(pace.percent(decimal.left), "70.6%")
close(at(decimal, 0), 70.6)
// Roles follow the five-hour limit, then the plan size, not the name.
const order = (...plans) => pace.summary({checked: now, accounts: plans}, now).rows[0].plans.map(p => p.plan).join()
const windowed = a => ({...a, limits: {...a.limits, idle: true}})
assert.equal(order(max, ultra), "Ultra,Max")
assert.equal(order(windowed(ultra), max), "Max,Ultra")
assert.equal(order(windowed(max), windowed(ultra)), "Ultra,Max")
assert.equal(pace.signed(claude.delta), "−13.3%")
assert.equal(shared.left, 80)
assert.equal(pace.signed(shared.delta), "−5.7%")
assert.equal(shared.risk, false)
assert.equal(personal.empty, now)
assert.equal(pace.signed(personal.delta), "−28.5%")
close(at(claude, 0), 80)
close(at(ai, 0), 70)
close(at(claude, 2, true), 60)
close(at(claude, 2), 110)
// Max's fallback average isn't additional demand after it refills.
close(at(claude, 3.5), 45 + 50)
close(at(shared, 6, true) * 2 + at(personal, 6, true), 140)
assert.equal(claude.downtime, 0)
assert.equal(ai.downtime, 88 * 3600)
assert.equal(ai.cut, 61)
assert.equal(at(ai, 3), 0)
assert.equal(at(ai, 6, true), 0)
assert.equal(at(ai, 6), 100)
// An earlier refill can run out again before the end of the shared chart.
const early = pace.summary({checked: now, accounts: [ultra, account("ChatGPT", 50, 1, 30)]}, now).rows[1]
assert.equal(early.plans[0].empty, null)
assert.equal(at(early, 5), 0)
close(early.downtime, 40 * 3600)
close(early.wait.end - early.wait.start, 40 * 3600)
assert.equal(early.wait.capped, false)
assert.equal(early.cut, 33)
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
assert.equal(pace.signed(project(account("Max", 40, 3.5, 10)).delta), "+10.1%")
assert.equal(pro.empty, now + 56 * 3600)
assert.equal(pace.duration(pro.empty - now), "2d 8h")
assert.equal(pace.summary(report, now + 300).rows[1].plans[0].empty, pro.empty)
assert.equal(project(account("Ultra", 76, 1, 24)).risk, false)
assert.equal(project(account("ChatGPT", 77, 1, 24)).risk, true)
assert.equal(project(account("Ultra", 77, 1, 24)).risk, true)
assert.equal(project(account("Ultra", 98, 1, null)).points.length, 1)
assert.equal(project(account("Ultra", 98, 1, 0)).empty, null)
// At one point per hour, a 45-minute balance covers a reset an hour
// away. An hour without a plan is acceptable; a minute more needs a cut.
for (const plan of ["Ultra", "Max", "ChatGPT"]) {
    const solo = minutes => pace.summary({checked: now, accounts: [
        account(plan, 99.25, minutes / 1440, 24)
    ]}, now).rows[0]
    const exact = solo(60)
    assert.equal(exact.plans[0].risk, false)
    assert.equal(exact.cut, undefined)
    close(exact.downtime, 900)
    close(at(exact.plans[0], 1/24), 100)
    assert.equal(solo(61).plans[0].risk, true)
    assert.equal(solo(105).cut, undefined)
    assert.equal(solo(106).cut, 3)
    assert.equal(solo(10).delta, 0.75)
}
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
// With both accounts available Paced reset shields a depleted Ultra. Other users
// keep spending there; only our 75% moves to Max, at twice the quota rate.
const busy = {...account("Ultra", 80, 3, 24), split: {mine: 3, other: 1}}
const route = (routing, m) => pace.summary({checked: now, routing, accounts: [busy, m]}, now).rows[0]
const fresh = account("Max", 0, 2, 0)
const nativeOnly = {...account("Ultra", 0, 3, 24), split: {mine: 24, other: 0, routable: 0}}
const direct = pace.summary({checked: now, routing:"max-first", accounts:[nativeOnly, fresh]}, now).rows[0]
close(at(direct.plans[0], 1), 76)
close(at(direct.plans[1], 1), 100)
const tightNative = {...account("Ultra", 88, 1, 24), split: nativeOnly.split}
const nativeCut = a => pace.summary({checked: now, routing:"max-first", accounts:[a, max]}, now).rows[0].cut
assert.equal(nativeCut(tightNative), 48)
assert.equal(nativeCut({...tightNative, split: {mine: 6, other: 18, routable: 0}}), null)
const defaultRoute = route("paced-reset", fresh)
const warmup = route("paced-reset", {...account("Max", 0, 7, null), sampleSeconds: null})
close(at(warmup.plans[1], 0.5), 82)
const partialDay = route("paced-reset", {...account("Max", 1, 7 - 1/24, 24), sampleSeconds:3600})
close(at(partialDay.plans[1], 0.5), 80.5)
close(at(defaultRoute.plans[0], 0.5), 17)
close(at(defaultRoute.plans[1], 0.5), 82)
close(at(route("ultra-first", fresh).plans[0], 0.5), 8)
close(at(route("soonest-reset", fresh).plans[0], 0.5), 17)
assert.equal(defaultRoute.wait, null)
assert.equal(defaultRoute.plans[0].risk, false)
const tiny = route("max-first", account("Max", 99, 2, 0))
close(at(tiny.plans[0], 0.5), 8.5)
close(tiny.downtime, 2 * day - 20.5 * 3600)
assert.ok(tiny.cut > 0)
const blocked = {...fresh, limits: {...fresh.limits, session: {used: 100, reset: now + 3600}}}
close(at(route("paced-reset", blocked).plans[0], 1 / 24), 19)
const bothBlocked = pace.summary({checked: now, routing: "paced-reset", accounts: [blocked,
    {...ultra, limits: {...ultra.limits, session: {used: 100, reset: now + 1500}}}
]}, now).rows[0]
assert.deepEqual({...bothBlocked.wait}, {start: now, end: now + 1500, capped: true})
assert.equal(pace.routeAt(bothBlocked, now), "Limited")
assert.equal(pace.routeAt(bothBlocked, now + 1500), "Ultra")
assert.equal(bothBlocked.cut, undefined)
assert.equal(defaultRoute.cut, undefined)
// At 2h elapsed, 55% used is ten points beyond the 45% threshold.
const fast = {...fresh, limits: {...fresh.limits, session: {used: 55, reset: now + 3 * 3600}}}
const slack = account("Ultra", 10, 3, 24)
const firstRoute = u => pace.routeAt(pace.summary({checked: now, routing: "paced-reset", accounts: [u, fast]}, now).rows[0], now)
// Ultra is behind its week. It needs six points to carry the three hours
// until Max's 5h reset, plus two spare.
assert.equal(firstRoute(account("Ultra", 91, 1, 48)), "Ultra")
assert.equal(firstRoute(account("Ultra", 93, 1, 48)), "Max")
// Max is behind its week too, but resets a day before Ultra. Spend it first if
// Ultra can carry the 24 points until then, plus two spare.
const lastMax = u => pace.routeAt(pace.summary({checked: now, routing: "paced-reset", accounts: [
    {...account("Ultra", u, 2, 24), workload: {mine: Array(24).fill(0.5), external: Array(24).fill(0.5),
        pinned: 1, ratio: 0.5, burst: 0, until: now}}, account("Max", 95, 1, 0)]}, now).rows[0], now)
assert.equal(lastMax(74), "Max")
assert.equal(lastMax(75), "Ultra")
const paired = (u, m) => pace.summary({checked: now, routing: "paced-reset", accounts: [u, m]}, now).rows[0].plans
close(at(paired(slack, fresh)[0], 1 / 24), 90)
const diversion = pace.summary({checked: now, routing: "paced-reset", accounts: [slack, fast]}, now).rows[0]
assert.equal(pace.routeAt(diversion, now + 1799), "Ultra")
assert.equal(pace.routeAt(diversion, now + 1800), "Max")
// New chats move back right away, ongoing ones keep using some Ultra.
assert.ok(at(diversion.plans[0], 1 / 24) < 89.5)
assert.ok(at(diversion.plans[1], 1 / 24) < 100)
close(at(diversion, 1 / 24), 139)
const active = paired({...slack, recentRequests: 20}, {...fresh, recentRequests: 20})
assert.ok(at(active[0], 1 / 24) < 90)
close(at(active[0], 1 / 24), at(active[0], 2 / 24))
// A learned 5h cost makes a working Max run hot before hitting its cap.
const calibrated = {...fresh, sessionCost: 25}
const forecast = (routing, m) => pace.summary({checked: now, routing, accounts: [slack, m]}, now).rows[0]
const paced = forecast("paced-reset", calibrated)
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
// Check the smallest cut with staggered weekly and five-hour caps. Waits add up to
// more than an hour here, but only the longest one counts.
const uneven = [account("Ultra", 85, 39 / 24, 43), account("Max", 32, 29 / 24, 3)]
uneven[0].limits.session = {used: 53, reset: now + 3600}
uneven[1].limits.session = {used: 57, reset: now + 3600}
assert.equal(pace.summary({checked: now, routing: "paced-reset", accounts: [
    {...uneven[0], sessionCost: 18, recentRequests: 8},
    {...uneven[1], sessionCost: 7, recentRequests: 10}
]}, now).rows[0].cut, 6)
assert.equal(pace.routeAt(forecast("paced-reset", fresh), now + 2 * day), "Ultra")
close(at(paired(account("Ultra", 10, 1, 24), fresh)[0], 1 / 24), 89)
const outside = {...openai, split: {mine: 0, other: 10}}
assert.equal(pace.summary({checked: now, accounts:[outside]}, now).rows[0].cut, null)
// Prior routing should not force all observed personal usage into the Ultra
// reserve. Leave room for external demand, pinned work and Max overflow.
const joint = {mine: Array(24).fill(1), external: Array(24).fill(0.25),
               pinned: 0.5, ratio: 0.5, burst: 2, until: now + 3600}
// With a learned workload, covering Max's 5h deficit takes 3h of our work and
// other users' (3.6), the burst (1) and two spare points.
const covering = {...joint, mine: Array(24).fill(0.6), external: Array(24).fill(0.6), pinned: 1, burst: 1}
const cover = used => firstRoute({...account("Ultra", used, 2, 28.8), workload: covering})
assert.equal(cover(93.3), "Ultra")
assert.equal(cover(93.5), "Max")
const sharedLoad = {...account("Ultra", 78, 1, 50), workload: joint, recentRequests: 1}
const pairRow = (u, m, routing="paced-reset") => pace.summary({checked:now, accounts:[u, m], routing}, now).rows[0]
const spare = pairRow(sharedLoad, {...fresh, recentRequests: 1})
const target = now + day - 900
const parallel = {...joint, surge:4, observed:now}
const peak = pace.jointDemand(parallel, spare.plans, now, now + 2 * day)
close(peak(now, target).incoming, 3)
close(peak(now + 1800, target).incoming, 1.5)
close(peak(now + 3600, target).incoming, 1)
const hot = pace.schedule([{...spare.plans[0],source:{...sharedLoad,workload:parallel}},spare.plans[1]],now,now+7200)
close(hot.reduce((sum,s)=>sum+s.mine*(s.until-s.t),0)/spare.plans[0].price,4)
const demand = pace.jointDemand(joint, spare.plans, now, now + 2 * day)(now, target)
close(demand.bridge, 24) // Max still has to cover the full interval to refill.
close(pace.protectedDemand(demand, 100, {}, now, target), 0.25 * 23.75 + 1 + 2)
close(pace.protectedDemand(demand, 10, {}, now, target), 0.25 * 23.75 + 18.75 + 2)
assert.equal(pace.routeAt(spare, now), "Ultra")
const earliest = u => pace.routeAt(pairRow(u, fresh, "paced-reset"), now)
assert.equal(earliest(account("Ultra", 60, 1, 10)), "Ultra")
assert.equal(earliest(account("Ultra", 95, 1, 10)), "Max")
assert.equal(earliest(account("Ultra", 99, 1/24, 50)), "Max")
assert.equal(pace.routeAt(pairRow(account("Ultra", 88, 1, 10), account("Max", 70, 3, 10), "paced-reset"), now), "Max")
// At 1.2 points per hour, Ultra runs out an hour early. Max is behind
// weekly pace but has enough to cover the six hours until Ultra refills.
const hourlyLoad = {mine: Array(24).fill(0.6), external: Array(24).fill(0.6),
                    pinned: 1, ratio: 0.5, burst: 0, until: now}
const shortUltra = {...account("Ultra", 94, 6/24, 28.8), workload: hourlyLoad, recentRequests: 1}
const bridge = account("Max", 90, 3, 0)
const pacedRow = (u, m) => pairRow(u, m, "paced-reset")
assert.equal(pace.routeAt(pacedRow(shortUltra, bridge), now), "Max")
assert.equal(pace.routeAt(pacedRow({...shortUltra, recentRequests: 0,
    workload: {...hourlyLoad, pinned: null}}, bridge), now), "Ultra")
assert.equal(pace.routeAt(pacedRow(shortUltra, account("Max", 91, 3, 0)), now), "Ultra")
const tight = {...bridge, sessionCost: 20,
    limits: {...bridge.limits, session: {used: 60, reset: now + 7200}}}
assert.equal(pace.routeAt(pacedRow({...shortUltra, workload: {...hourlyLoad, cost: 20}}, tight), now), "Ultra")
const shortMax = {...account("Max", 95.2, 6/24, 0), recentRequests: 1}
const room = {...slack, workload: {...hourlyLoad, pinned: 0}}
assert.equal(pace.routeAt(pacedRow(room, shortMax), now), "Ultra")
// The other plan is capped for five hours. Ultra running out early leaves its
// other users without a plan, but Max's matters only through our own downtime.
for (const plan of ["Ultra", "Max"]) {
    const other = account(plan === "Ultra" ? "Max" : "Ultra", 0, 6/24, 0)
    other.limits.session = {used: 100, reset: now + 5 * 3600}
    const only = left => pacedRow(windowed(account(plan, 100 - left, 6/24, 24)), other)
    const i = plan === "Ultra" ? 0 : 1
    assert.equal(only(6).plans[i].risk, false)
    assert.equal(only(4).plans[i].risk, plan === "Ultra")
    assert.equal(only(4).cut, undefined)
    assert.equal(only(3.9).plans[i].risk, true)
    assert.ok(only(3.9).cut > 0)
}
// External use of 0.6 points/hour needs 0.45 at 20:00 to reach 20:45.
const last = {...account("Ultra", 99.6, 1/24, 24), workload: hourlyLoad}
assert.equal(pace.routeAt(pacedRow(last, bridge), now), "Max")
const outsideOnly = left => pacedRow({...account("Ultra", 100 - left, 1/24, 24),
    workload: {...hourlyLoad, mine: Array(24).fill(0)}}, bridge)
const atTarget = outsideOnly(0.45)
close(atTarget.plans[0].empty, now + 45 * 60)
assert.equal(atTarget.plans[0].risk, false)
assert.equal(atTarget.cut, undefined)
assert.equal(outsideOnly(0.44).plans[0].risk, true)
// The shaded split can change even when the total and measured pace match.
const onMax = forecast("max-first", fresh), onUltra = forecast("ultra-first", fresh)
close(at(onMax, 0.5), at(onUltra, 0.5))
assert.equal(onMax.delta, onUltra.delta)
assert.ok(at(onMax.plans[0], 0.5) > at(onUltra.plans[0], 0.5))
assert.equal(pace.routeAt(onMax, now), "Max")
assert.equal(pace.routeAt(onUltra, now), "Ultra")
for (const mode of ["paced-reset", "max-first", "ultra-first"])
    assert.equal(pace.routeAt(forecast(mode, max), now), "Ultra")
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
assert.equal(pace.grant({checkedAt: now * 1000, left: 0, total: 0}, now * 1000), "$0 · No active grant")
// Two hours into a five-hour window, 70% left is ten points ahead of the 60% pace.
const session = project({...account("Max", 10, 3, 10), limits: {weekly: {used: 10, reset: now + 3 * day},
    session: {used: 30, reset: now + 3 * 3600}}}).session
assert.equal(session.left, 70)
close(session.delta, 10)
assert.equal(project({...account("Max", 10, 3, 10), limits: {weekly: {used: 10, reset: now + 3 * day},
    session: {used: 30, reset: now - 1}}}).session.reset, null)
const limited = extra => project({...account("Max", 10, 3, 10), limits: {weekly: {used: 10, reset: now + 3 * day}, ...extra}})
assert.equal(limited({}).session, null)
assert.equal(limited({idle: true}).session.left, 100)
assert.equal(limited({idle: true}).session.reset, null)
const offers = limited({banked: [{label: "Old", left: 1, ends: now}, {label: "Full", left: 1, ends: now + day}]}).banked
assert.equal(pace.bankedResets(offers, t => "@" + (t - now)), "1× Full\nUse before @86400\nIn Claude: Settings > Usage")
// A banked weekly reset refills the plan when it expires, then the week resets as usual.
const bank = (a, ends, weekly = true) => ({...a, limits: {...a.limits, banked: [{label: "Full", left: 1, ends, weekly}]}})
const refill = project(bank(account("Max", 60, 3, 24), now + day))
assert.deepEqual([...refill.refills], [now + day, now + 3 * day])
assert.equal(refill.target, now + day - 900)
close(refill.delta, 40 - 100 * (day - 900) / (5 * day - 900))
assert.deepEqual([...refill.points.filter(p => p[0] === now + day).map(p => Math.round(p[1]))], [16, 100])
assert.deepEqual([...refill.points.filter(p => p[0] === now + 3 * day).map(p => Math.round(p[1]))], [52, 100])
assert.deepEqual([...project(bank(account("Max", 60, 3, 24), now + day, false)).refills], [now + 3 * day])
assert.deepEqual([...project(bank(account("Max", 60, 3, 24), now + 4 * day)).refills], [now + 3 * day])
const behind = account("Max", 70, 6, 1)
const routeNow = a => pace.summary({checked: now, accounts: [account("Ultra", 20, 5, 1), a], routing: "paced-reset"}, now).rows[0].routes[0][1]
assert.equal(routeNow(behind), 0)
assert.equal(routeNow(bank(behind, now + day)), 1)
assert.equal(pace.route([refill, project(account("Max", 1, 2, 1))], [40, 99], "soonest-reset", {}, now, {}), 1)
// The controller's tests run the same cases, so the forecast matches its routing.
function sharedChoice({mode, first, second, daily, workload}) {
    const flat = n => Array(24).fill(n)
    const load = workload && {...workload, mine: flat(workload.mine), external: flat(workload.external), fixed_max: flat(workload.fixed_max)}
    const row = pace.summary({checked: 0, routing: mode, accounts: [
        {plan: "Ultra", provider: "Claude", price: 200, daily, hourly: flat(daily / 24), limits: first, workload: load},
        {plan: "Max", provider: "Claude", price: 100, limits: second}
    ]}, 0).rows[0]
    return ["first", "second"][row.routes[0][1]]
}
for (const c of JSON.parse(fs.readFileSync(process.argv[3], "utf8")))
    assert.equal(sharedChoice(c), c.expect, c.name)
const credit = "$1,000.00 of $2,000.00 left · Expires Jan 3, 2027 (UTC)"
const tranche = {description: credit, checkedAt: now * 1000}
assert.equal(pace.grant(tranche, now * 1000), credit)
assert.equal(pace.grant(tranche, (now + 21600) * 1000), "")
const turns = free => pace.grantTurns({...tranche, free})
assert.equal(turns(2.49), "1 Opus turn")
assert.equal(turns(1.99), "0 Opus turns")
assert.equal(turns(10), "5 Opus turns")
assert.equal(pace.grantTurns(null), "")
