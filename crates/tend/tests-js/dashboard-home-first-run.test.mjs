// Home's "No tasks yet" needs a history read that answered in full for
// every host on the board (docs/proposals/APPROACHABLE.md, P1).
import test from "node:test";
import assert from "node:assert/strict";
import { historyComplete } from "../src/dashboard/web/home-board.mjs";

const whole = (alias) => ({ alias, unavailable: [], history: { items: [], truncated: false, unavailable: [] } });

test("a missing or partial history is never complete", () => {
  assert.equal(historyComplete(null, ["a"]), false);
  assert.equal(historyComplete({}, ["a"]), false);
  assert.equal(historyComplete({ hosts: [] }, ["a"]), false);
  assert.equal(historyComplete({ hosts: [whole("a")] }, []), false);
  assert.equal(historyComplete({ hosts: [whole("a")] }, ["a"]), true);
  assert.equal(historyComplete({ hosts: [whole("a"), { alias: "b", unavailable: ["relay timed out"], history: { items: [] } }] }, ["a", "b"]), false);
  assert.equal(historyComplete({ hosts: [{ ...whole("a"), history: { items: [], truncated: true } }] }, ["a"]), false);
  assert.equal(historyComplete({ hosts: [{ ...whole("a"), history: { items: [], unavailable: ["x"] } }] }, ["a"]), false);
});

test("every board host needs its own history section", () => {
  // A two-host board with only the local host's history.
  assert.equal(historyComplete({ hosts: [whole("a")] }, ["a", "b"]), false);
  // A section without a history object says nothing.
  assert.equal(historyComplete({ hosts: [whole("a"), { alias: "b", unavailable: [] }] }, ["a", "b"]), false);
  assert.equal(historyComplete({ hosts: [whole("a"), whole("b")] }, ["a", "b"]), true);
});
