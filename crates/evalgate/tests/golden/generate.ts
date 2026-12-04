// Generates ratchet-c308970263.json, the golden vectors of omp-evalgate (ADR 0061, slice R0).
//
// The vectors come from running the upstream functions themselves: this script reads
// packages/coding-agent/src/ratchet/ratchet.ts at the pinned commit from a local OMPv1
// (can1357/oh-my-pi) checkout, extracts the pure helpers verbatim (tCritical, meanAndHalf,
// seededRandom, splitCases, paired, and the T_CRITICAL table), and evaluates them under Bun.
// Floats are recorded as IEEE-754 binary64 bit patterns in hex so the Rust tests compare
// them exactly, independent of decimal parsing.
//
// Usage:
//   bun crates/evalgate/tests/golden/generate.ts <OMPv1 checkout> \
//     > crates/evalgate/tests/golden/ratchet-c308970263.json
import { spawnSync } from "node:child_process";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const COMMIT = "c308970263";
const FILE = "packages/coding-agent/src/ratchet/ratchet.ts";

const repo = process.argv[2];
if (!repo) throw new Error("usage: bun generate.ts <OMPv1 checkout>");

function git(...args: string[]): string {
	const result = spawnSync("git", ["-C", repo!, ...args], { encoding: "utf8" });
	if (result.status !== 0) throw new Error(`git ${args.join(" ")} failed: ${result.stderr}`);
	return result.stdout;
}

const commit = git("rev-parse", `${COMMIT}^{commit}`).trim();
const lines = git("show", `${commit}:${FILE}`).split("\n");

/** The upstream declaration starting at the line matching `start`, through its closing line. */
function extract(start: RegExp): string {
	const first = lines.findIndex(line => start.test(line));
	if (first < 0) throw new Error(`declaration not found: ${start}`);
	for (let last = first; last < lines.length; last++) {
		if (/^(\}|\];|\};)\s*$/.test(lines[last]!)) return lines.slice(first, last + 1).join("\n");
	}
	throw new Error(`unterminated declaration: ${start}`);
}

const FUNCTIONS = ["tCritical", "meanAndHalf", "seededRandom", "splitCases", "paired"];
const source = [
	/^const T_CRITICAL = \[/,
	/^export class RatchetError /,
	/^function tCritical\(/,
	/^function meanAndHalf\(/,
	/^function seededRandom\(/,
	/^export function splitCases\(/,
	/^function paired\(/,
]
	.map(extract)
	.map(text => text.replace(/^export /, ""))
	.join("\n\n");

const dir = mkdtempSync(join(tmpdir(), "evalgate-golden-"));
const modulePath = join(dir, "upstream.ts");
writeFileSync(modulePath, `${source}\n\nexport { meanAndHalf, paired, seededRandom, splitCases };\n`);
const upstream = await import(modulePath);
rmSync(dir, { recursive: true, force: true });

const view = new DataView(new ArrayBuffer(8));
function bits(value: number): string {
	view.setFloat64(0, value);
	return view.getBigUint64(0).toString(16).padStart(16, "0");
}
const maybe = (value: number | null) => (value === null ? null : bits(value));

const mulberry32 = [0, 1, 7, 42, 2024, 2147483647, 4294967295].map(seed => {
	const random = upstream.seededRandom(seed);
	return { seed, bits: Array.from({ length: 16 }, () => bits(random())) };
});

function tagged(count: number, tags: string[]): Record<string, string> {
	return Object.fromEntries(
		Array.from({ length: count }, (_, index) => [`case-${String(index).padStart(2, "0")}`, tags[index % tags.length]!]),
	);
}
const five = ["t0", "t1", "t2", "t3", "t4"];
const splitInputs: { cases: Record<string, string>; fraction: number; seed: number }[] = [
	{ cases: tagged(10, ["easy", "hard"]), fraction: 0.4, seed: 7 },
	{ cases: tagged(10, ["easy", "hard"]), fraction: 0.4, seed: 8 },
	{ cases: tagged(12, ["a", "b", "c"]), fraction: 0.25, seed: 2024 },
	{ cases: tagged(4, [""]), fraction: 0.4, seed: 42 },
	{ cases: tagged(5, five), fraction: 0.4, seed: 1 },
	{ cases: tagged(5, five), fraction: 0.6, seed: 1 },
	{ cases: tagged(23, ["x", "y", "z", "x"]), fraction: 0.3, seed: 4294967295 },
	// Integer-like keys, case, accents, and an astral character: JavaScript sorts by UTF-16 code units.
	{
		cases: { b: "x", a: "x", Z: "y", "10": "y", "9": "x", "\u00e9": "y", "a-1": "x", "\u{1F600}": "x", "\uFF01": "y" },
		fraction: 0.5,
		seed: 99,
	},
];
const split = splitInputs.map(({ cases, fraction, seed }) => {
	const state: { rounds: unknown[]; train_ids?: string[]; test_ids?: string[] } = { rounds: [] };
	upstream.splitCases(state, cases, fraction, seed);
	return { cases: Object.entries(cases), test_fraction: bits(fraction), seed, train: state.train_ids, test: state.test_ids };
});

const series: number[][] = [
	[],
	[0.5],
	[1, 0],
	[0.1, 0.2, 0.3],
	[0.7, 0.9, 0.8, 0.6],
	[0.95, 1, 1, 0.9, 1],
	[1e-9, 3e-9, -2e-9],
	Array.from({ length: 30 }, (_, index) => Math.cos(index)),
	Array.from({ length: 31 }, (_, index) => Math.sin(index + 1)),
	Array.from({ length: 32 }, (_, index) => (index % 7) / 7),
	Array.from({ length: 100 }, (_, index) => ((index * 37) % 101) / 101),
];
const mean_and_half = series.map(values => {
	const summary = upstream.meanAndHalf(values);
	return { values: values.map(bits), n: summary.n, mean: maybe(summary.mean), half: maybe(summary.half) };
});

type Means = Record<string, number>;
const ids = (count: number) => Array.from({ length: count }, (_, index) => `c${index}`);
const over = (count: number, value: (index: number) => number): Means =>
	Object.fromEntries(ids(count).map((id, index) => [id, value(index)]));
const three = { candidate: { a: 0.9, b: 0.8, c: 0.85 }, reference: { a: 0.5, b: 0.6, c: 0.55 } };
const pairedInputs: { ids: string[]; candidate: Means; reference: Means; direction: "higher" | "lower" }[] = [
	{ ids: ["a", "b", "c"], ...three, direction: "higher" },
	{ ids: ["a", "b", "c"], ...three, direction: "lower" },
	{ ids: ["a", "b", "c", "d"], candidate: { a: 0.5, b: 0.6, c: 0.4, d: 0.5 }, reference: { a: 0.5, b: 0.5, c: 0.5, d: 0.5 }, direction: "higher" },
	{ ids: ["a", "b", "c"], candidate: { a: 1, b: 1 }, reference: { a: 0, b: 0, c: 1 }, direction: "higher" },
	{ ids: ["a", "b"], candidate: { a: 1, b: 1 }, reference: { a: 1, b: 1 }, direction: "higher" },
	{ ids: ["a"], candidate: { a: 2 }, reference: { a: 1 }, direction: "higher" },
	{ ids: ids(12), candidate: over(12, i => 0.5 + 0.1 * Math.sin(i)), reference: over(12, i => 0.5 + 0.1 * Math.cos(i)), direction: "lower" },
	{ ids: ids(40), candidate: over(40, i => 0.3 + 0.01 * ((i * 7) % 5)), reference: over(40, i => 0.3 + 0.01 * ((i * 3) % 5)), direction: "higher" },
];
const toMeans = (values: Means) =>
	new Map(Object.entries(values).map(([id, value]) => [id, new Map([["score", value]])]));
const paired = pairedInputs.map(input => {
	const delta = upstream.paired(toMeans(input.candidate), toMeans(input.reference), input.ids, "score", input.direction);
	return {
		ids: input.ids,
		candidate: Object.entries(input.candidate).map(([id, value]) => [id, bits(value)]),
		reference: Object.entries(input.reference).map(([id, value]) => [id, bits(value)]),
		direction: input.direction,
		n: delta.n,
		mean: maybe(delta.mean),
		half: maybe(delta.half),
		verdict: delta.verdict,
	};
});

const golden = {
	source: {
		repository: "can1357/oh-my-pi",
		commit,
		file: FILE,
		functions: FUNCTIONS,
		generator: "crates/evalgate/tests/golden/generate.ts",
		floats: "IEEE-754 binary64 bit patterns, big-endian hex",
	},
	mulberry32,
	split,
	mean_and_half,
	paired,
};
process.stdout.write(`${JSON.stringify(golden, null, "\t")}\n`);
