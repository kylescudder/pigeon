// The browser suite answers native commands with in-page fakes, so it cannot
// notice when the frontend and the Tauri shell stop agreeing. These checks read
// the sources on both sides and fail on any mismatch a user would hit at run
// time: an unregistered or unpermitted command, a renamed argument, or a fake
// for a command that no longer exists.
import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const root = resolve(import.meta.dir, "../..");
const read = (path: string) => readFileSync(join(root, path), "utf8");

/** Commands no main-window capability may grant (see lib.rs). */
const UNPERMITTED = new Set(["viewer_probe_reached"]);
/** Registered commands the main frontend never calls itself. */
const NOT_CALLED_BY_FRONTEND = new Set(["viewer_probe_reached"]);
/** Parameters Tauri injects rather than reading from the invoke arguments. */
const INJECTED = /^(AppHandle|tauri::(AppHandle|Webview|WebviewWindow|Window)|(tauri::)?State<.*>)$/;

const camel = (name: string) => name.replace(/_([a-z])/g, (_, c: string) => c.toUpperCase());

function registeredCommands(): string[] {
  const lib = read("src-tauri/src/lib.rs");
  const list = lib.match(/generate_handler!\[([\s\S]*?)\]/)?.[1];
  if (!list) throw new Error("generate_handler! not found in src-tauri/src/lib.rs");
  return list
    .split(",")
    .map((item) => item.trim().split("::").pop()!)
    .filter(Boolean);
}

function manifestCommands(): string[] {
  const build = read("src-tauri/build.rs");
  const list = build.match(/\.commands\(&\[([\s\S]*?)\]\)/)?.[1];
  if (!list) throw new Error("AppManifest commands not found in src-tauri/build.rs");
  return [...list.matchAll(/"([a-z_]+)"/g)].map((m) => m[1]!);
}

function permittedCommands(): string[] {
  const capability = JSON.parse(read("src-tauri/capabilities/main.json"));
  return (capability.permissions as string[])
    .filter((p) => p.startsWith("allow-"))
    .map((p) => p.slice("allow-".length).replaceAll("-", "_"));
}

/** Each command's argument names as the frontend must send them. */
function rustArguments(): Map<string, string[]> {
  const sources = ["src-tauri/src/lib.rs", "src-tauri/src/mail.rs", "src-tauri/src/desktop.rs"].map(read);
  const commands = new Map<string, string[]>();
  for (const source of sources) {
    for (const match of source.matchAll(
      /#\[tauri::command\]\s*(?:pub(?:\(crate\))?\s+)?(?:async\s+)?fn\s+([a-z_]+)\s*\(([\s\S]*?)\)\s*(?:->|\{)/g,
    )) {
      const params = match[2]!
        .split(/,(?![^<]*>)/)
        .map((p) => p.trim())
        .filter(Boolean)
        .map((p) => {
          const colon = p.indexOf(":");
          return { name: p.slice(0, colon).trim().replace(/^mut\s+/, ""), type: p.slice(colon + 1).trim() };
        })
        .filter((p) => !INJECTED.test(p.type))
        .map((p) => camel(p.name));
      commands.set(match[1]!, params.sort());
    }
  }
  return commands;
}

/** Each command the frontend invokes, with the argument names it sends. */
function frontendCalls(): Map<string, string[]> {
  const source = read("src/lib/native.ts");
  const calls = new Map<string, string[]>();
  for (const match of source.matchAll(/invoke(?:<[^(]*?>)?\(\s*"([a-z_]+)"\s*(,\s*\{([\s\S]*?)\})?\s*\)/g)) {
    const body = match[3] ?? "";
    // Top-level keys only: drop nested braces/brackets/parentheses first.
    let flat = body;
    for (let previous = ""; previous !== flat; ) {
      previous = flat;
      flat = flat.replace(/\([^()]*\)|\[[^[\]]*\]|\{[^{}]*\}/g, "");
    }
    const keys = flat
      .split(",")
      .map((part) => part.trim().match(/^([A-Za-z_$][\w$]*)/)?.[1])
      .filter((key): key is string => Boolean(key));
    calls.set(match[1]!, keys.sort());
  }
  return calls;
}

function fixtureCommands(): Map<string, string[]> {
  const dir = join(root, "tests/e2e");
  const handled = new Map<string, string[]>();
  for (const file of readdirSync(dir).filter((f) => f.endsWith(".spec.ts"))) {
    for (const match of readFileSync(join(dir, file), "utf8").matchAll(/case\s+"([a-z_]+)"\s*:/g)) {
      handled.set(match[1]!, [...(handled.get(match[1]!) ?? []), file]);
    }
  }
  return handled;
}

describe("native command contract", () => {
  const registered = registeredCommands();
  const calls = frontendCalls();
  const args = rustArguments();

  test("the parsers found the commands on both sides", () => {
    expect(registered.length).toBeGreaterThan(40);
    expect(calls.size).toBeGreaterThan(40);
    expect(args.size).toBe(registered.length);
  });

  test("every registered command is declared to the capability system", () => {
    expect(manifestCommands().sort()).toEqual([...registered].sort());
  });

  test("the main window is granted every command it needs and nothing unknown", () => {
    const permitted = permittedCommands();
    expect(permitted.filter((c) => !registered.includes(c))).toEqual([]);
    expect(registered.filter((c) => !UNPERMITTED.has(c) && !permitted.includes(c))).toEqual([]);
    expect(permitted.filter((c) => UNPERMITTED.has(c))).toEqual([]);
  });

  test("every command the frontend calls is registered and permitted", () => {
    const permitted = permittedCommands();
    const missing = [...calls.keys()].filter((c) => !registered.includes(c) || !permitted.includes(c));
    expect(missing).toEqual([]);
    const uncalled = registered.filter((c) => !calls.has(c) && !NOT_CALLED_BY_FRONTEND.has(c));
    expect(uncalled).toEqual([]);
  });

  test("the frontend sends exactly the arguments each command reads", () => {
    const mismatched = [...calls]
      .filter(([command, sent]) => JSON.stringify(sent) !== JSON.stringify(args.get(command)))
      .map(([command, sent]) => ({ command, sent, expected: args.get(command) }));
    expect(mismatched).toEqual([]);
  });

  test("browser fakes only answer commands the real app has", () => {
    const fakes = [...fixtureCommands()].filter(([command]) => !registered.includes(command));
    expect(fakes).toEqual([]);
  });
});

function files(dir: string, pattern: RegExp): string[] {
  return readdirSync(join(root, dir), { recursive: true, encoding: "utf8" })
    .filter((file) => pattern.test(file))
    .map((file) => join(dir, file));
}

describe("committed tests", () => {
  test("browser specs have no focused, skipped or placeholder tests", () => {
    const banned = /\b(?:test|describe|it)(?:\.\w+)*\.(only|skip|fixme|todo|skipIf|todoIf)\b/;
    const offenders = files("tests/e2e", /\.ts$/).flatMap((file) =>
      read(file)
        .split("\n")
        .map((line, index) => ({ file, line: index + 1, text: line.trim() }))
        .filter(({ text }) => banned.test(text)),
    );
    expect(offenders).toEqual([]);
  });

  // Ignored Rust tests run only where a runner passes --ignored for them.
  // Each must say why, and its file must have that runner.
  const RUNNERS: Record<string, string> = {
    "crates/pigeon-core/tests/imap_server.rs": "tools/mail-test/run.sh",
    "crates/pigeon-core/tests/smtp_server.rs": "tools/mail-test/run.sh",
    "crates/pigeon-core/tests/secret_service.rs": "nix/package.nix",
    "src-tauri/tests/native_e2e.rs": "tools/native-e2e/in-container.sh",
    // A manual performance gate, documented in the README.
    "crates/pigeon-core/tests/search_benchmark.rs": "README.md",
  };

  test("every ignored Rust test gives a reason and has a runner", () => {
    const rust = [...files("crates", /\.rs$/), ...files("src-tauri/src", /\.rs$/), ...files("src-tauri/tests", /\.rs$/)];
    const problems: string[] = [];
    for (const file of rust) {
      const source = read(file);
      for (const match of source.matchAll(/#\[ignore([^\]]*)\]/g)) {
        if (!/^\s*=\s*"[^"]+"\s*$/.test(match[1] ?? "")) problems.push(`${file}: #[ignore] without a reason`);
        const runner = RUNNERS[file];
        const name = file.split("/").pop()!.replace(/\.rs$/, "");
        if (!runner) problems.push(`${file}: ignored tests with no runner`);
        else if (!new RegExp(`--test ${name}\\b[\\s\\S]*?--ignored`).test(read(runner)))
          problems.push(`${file}: ${runner} does not run it with --ignored`);
      }
    }
    expect([...new Set(problems)]).toEqual([]);
  });
});
