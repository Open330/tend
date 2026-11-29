// Home's "No tasks yet" needs a history read that answered for every host
// in full (docs/proposals/APPROACHABLE.md, P1).
import test from "node:test";
import assert from "node:assert/strict";
import { historyComplete } from "../src/dashboard/web/home-board.mjs";

test("a missing or partial history is never complete", () => {
  assert.equal(historyComplete(null), false);
  assert.equal(historyComplete({}), false);
  assert.equal(historyComplete({ hosts: [] }), false);
  const whole = { alias: "a", unavailable: [], history: { items: [], truncated: false, unavailable: [] } };
  assert.equal(historyComplete({ hosts: [whole] }), true);
  assert.equal(historyComplete({ hosts: [whole, { alias: "b", unavailable: ["relay timed out"], history: { items: [] } }] }), false);
  assert.equal(historyComplete({ hosts: [{ ...whole, history: { items: [], truncated: true } }] }), false);
  assert.equal(historyComplete({ hosts: [{ ...whole, history: { items: [], unavailable: ["x"] } }] }), false);
});
