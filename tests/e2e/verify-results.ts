// Fails a full browser run that passed only because tests went missing, were
// skipped, or passed on retry. Reads the JSON report from playwright.config.ts.
import { existsSync, readFileSync } from "node:fs";

// Raise this when adding tests. Lowering it needs a reason in the PR.
const MINIMUM_TESTS = 186;

const artifacts = process.env.PIGEON_E2E_ARTIFACTS ?? "evidence/playwright";
const path = `${artifacts}/results.json`;
if (!existsSync(path)) {
  console.error(`No Playwright results at ${path}; the suite did not run.`);
  process.exit(1);
}
const { stats } = JSON.parse(readFileSync(path, "utf8")) as {
  stats: { expected: number; unexpected: number; flaky: number; skipped: number };
};
const problems = [
  stats.unexpected > 0 && `${stats.unexpected} failed`,
  stats.flaky > 0 && `${stats.flaky} passed only on retry`,
  stats.skipped > 0 && `${stats.skipped} skipped`,
  stats.expected < MINIMUM_TESTS &&
    `only ${stats.expected} passed; at least ${MINIMUM_TESTS} must run`,
].filter(Boolean);
if (problems.length) {
  console.error(`Browser suite results are not acceptable: ${problems.join(", ")}.`);
  process.exit(1);
}
console.log(`Browser suite: ${stats.expected} passed, none skipped, failed or flaky.`);
