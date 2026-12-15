const assert = require("node:assert/strict")
const vm = require("node:vm")
const fs = require("node:fs")
const pace = {}
vm.runInNewContext(fs.readFileSync(process.argv[2], "utf8"), pace)

const now = 1797286443
function account(name, provider, price, used, days) {
    return { name, provider, price, limits: { weekly: { used, reset: now + days * 86400 } } }
}
const accounts = [
    account("Ultra", "Claude", 200, 0, 6.9),
    account("Max", "Claude", 100, 86, 4.1),
    account("ChatGPT", "OpenAI", 100, 30, 6.5)
]
function summary(filter, rows = accounts, recent = false) {
    return pace.summary({ accounts: rows, checked: now }, filter, now, recent)
}
const all = summary("All")
assert.equal(all.remaining, 71)
const [claude, openai] = all.pools
assert.deepEqual(Array.from(all.accounts, a => a.delta), [-44.6, -22.9, 1.4])
assert.equal(claude.at.name, "Max")
assert.equal(claude.delta, 6.1)
assert.equal(openai.delta, -22.9)
assert.ok(Math.abs(openai.gap - 4.9) < 0.00001)
assert.ok(Math.abs(all.pools[1].safe - 70 / 6.5) < 0.0001)
assert.equal(summary("Claude").pools[0].gap, null)
const refill = summary("Claude", [account("Max","Claude",100,100,3.5), account("Ultra","Claude",200,10,6.3)])
assert.equal(refill.accounts[1].delta, 0)
assert.equal(refill.pools[0].delta, 3.3) // 60% left + 33⅓% from Max before 90% is due
// With two days to Ultra's reset, spend one day on Max and one on Ultra.
const max = { ...account("Howard","Claude",100,0,5), plan: "Max" }
const ultra = { ...account("Voxride","Claude",200,0,2), plan: "Ultra" }
const prefer = (a, b) => pace.preference({checked: now, accounts: [a, b], routing: "auto"}, now)
assert.match(prefer({...max, priority: 1}, {...ultra, priority: 0}), /^Howard .*Max first/)
assert.match(prefer({...max, priority: 0}, {...ultra, priority: 0}), /^Voxride .*earliest reset/)
assert.match(prefer({...max, cooling: true}, ultra), /^Voxride .*Howard unavailable/)
assert.match(prefer({...max, limits: {...max.limits, session: {used: 100, reset: now + 30}}}, ultra), /Howard 5h limit/)
assert.equal(prefer({...max, cooling: true}, {...ultra, cooling: true}), "No Claude account available")
assert.equal(prefer({provider: "Claude", unavailable: true}, ultra), "Claude preference unavailable")
const measured = summary("Claude", [{...max, daily: 40}, {...ultra, daily: 20}]).accounts
assert.equal(measured[0].exhaustion, "Lasts to reset")
assert.equal(measured[1].exhaustion, now + 2.5 * 86400)
assert.equal(refill.accounts[0].exhaustion, "Weekly limit reached")
assert.equal(refill.accounts[1].exhaustion, "Learning usage")
const ordered = summary("Claude", [max, ultra]).pools[0]
assert.equal(ordered.at.name, "Voxride")
assert.equal(ordered.delta, 52.4)
assert.ok(Math.abs(ordered.events[0].delta - 100 / 7) < 1e-6)
function firstRefill(routing, accounts) {
    return pace.summary({ checked: now, accounts, routing }, "Claude", now, false).pools[0].events[0].delta
}
assert.equal(firstRefill("max-first", [max, ultra]), 0)
assert.ok(Math.abs(firstRefill("soonest-reset", [max, ultra]) - 200 / 7) < 1e-6)
assert.ok(Math.abs(firstRefill("ultra-first", [max, ultra]) - 200 / 7) < 1e-6)
const earlyMax = { ...account("Howard","Claude",100,0,1), plan: "Max" }
assert.equal(firstRefill("ultra-first", [earlyMax, ultra]), 0)
assert.ok(Math.abs(firstRefill("auto", [earlyMax, ultra]) - 100 / 7) < 1e-6)
const renewed = summary("Claude", [{ ...account("Howard","Claude",100,100,1), plan: "Max" },
    account("Voxride","Claude",200,0,4)]).pools[0]
assert.equal(renewed.delta, 38.1) // Ultra used on day one and in its last 24h.
assert.equal(summary("OpenAI").remaining, 70)
assert.ok(all.points.every(p => p.left >= 0 && p.left <= 100))
assert.equal(all.points.filter(p => p.refill).length, 3)
const idle = summary("All", accounts.map(a => ({...a, daily: 0})), true)
assert.equal(idle.accounts[0].delta, 14)
assert.equal(pace.paceLabel(idle.pools[0]), "4.7% expiring")
assert.equal(pace.deadline(idle.pools[0]), "Max resets in 4d 2h")
const split = summary("All", [account("A","Claude",100,90,4), account("ChatGPT","OpenAI",100,0,1)])
assert.equal(pace.signed(split.pools[0].delta), "−47.1%")
assert.equal(pace.signed(split.pools[1].delta), "+85.7%")
assert.equal(pace.deadline(split.pools[1]), "Resets in 1d 0h")
const staggered = summary("Claude", [account("First","Claude",100,99,1),account("Later","Claude",200,0,3)])
assert.equal(staggered.pools[0].at.name, "Later")
assert.ok(staggered.pools[0].expiring)
const capped = account("Max","Claude",100,0,1)
const weekly = summary("Claude", [capped]).pools[0].delta
capped.limits.session = { used: 100, reset: now + 5400 }
assert.equal(summary("Claude", [capped]).pools[0].delta, weekly)
assert.equal(summary("OpenAI", [account("ChatGPT","OpenAI",100,1,6.99)]).pools[0].delta, -0.9)
const both = summary("All", [account("A","Claude",100,90,4), account("B","OpenAI",100,55,4)])
assert.ok(both.pools.every(p => p.delta < 0))
assert.ok(summary("All", [{ name: "broken", unavailable: true }, ...accounts]).error)
assert.ok(summary("All", [account("A","OpenAI",100,25,0)]).error)
assert.equal(pace.grant({provider: "claudeplatform", usage: { providerCost: {balance: 100} }}, Date.now()), "")
const credit = "$1,000.00 of $2,000.00 left · Expires Jan 3, 2027 (UTC)"
const halfway = Date.UTC(2026, 11, 18, 12)
assert.equal(pace.grantPace(credit, halfway).delta, 0)
assert.equal(pace.grantPace(credit, halfway).daily, 1000 / 15.5)
assert.equal(pace.grantPace(credit, halfway + 86400000).delta, 3.2)
assert.equal(pace.grantPace("$40 of $100 left · Expires Mar 31 (UTC)", Date.UTC(2027, 2, 15, 12)).delta, -10)
assert.equal(pace.grantPace(credit, Date.UTC(2027, 0, 3)), null)
assert.equal(pace.grantPace("$10 of $20 left", halfway), null)
const costs = Array.from({ length: 30 }, (_, i) => 30 - i)
assert.equal(pace.grantReviews(credit, costs), "≈37 Opus reviews")
assert.equal(pace.grantReviews("$9.00 of $200.00 left", [9, 0]), "≈1 Opus review")
assert.equal(pace.grantReviews(credit, []), "")
assert.equal(pace.grantReviews("", costs), "")
