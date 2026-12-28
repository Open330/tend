// Home's two languages say the same things: a word missing from one shows
// as a blank there.
import test from "node:test";
import assert from "node:assert/strict";
import { stringsFor } from "../src/dashboard/web/home-strings.mjs";

const missing = (from, to, path = "") => Object.keys(from).flatMap((key) => {
  const at = path + key;
  if (to[key] === undefined) return [at];
  if (typeof from[key] !== typeof to[key]) return [`${at} (kind)`];
  return from[key] && typeof from[key] === "object" ? missing(from[key], to[key], `${at}.`) : [];
});

test("every word Home has in English is there in Korean", () => {
  assert.deepEqual(missing(stringsFor("en"), stringsFor("ko")), []);
  assert.equal(stringsFor("ko").connected, "tendd");
});

test("Korean has no word English lost", () => {
  assert.deepEqual(missing(stringsFor("ko"), stringsFor("en")), []);
});
