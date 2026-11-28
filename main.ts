// The harness driver: the harness runs `node /bot/main.ts` (node22). It reads
// every case from /input/cases.json (a JSON array of {id, input}), answers
// each one alone, and writes /output/answers.json: a JSON array of the
// answers, one per case and in the cases' order. The entry is deterministic:
// two runs on one set write the same bytes. Outside a container
// MAKEFUN_INPUT_DIR and MAKEFUN_OUTPUT_DIR stand in for /input and /output.
//
// The solver is the Rust port of solve.js, compiled to wasm32 and embedded
// as base64 in wasm.mjs (built from src/solver.rs; see wasm.mjs for the
// build record). main.ts instantiates it once, writes each case's two texts
// into the module's linear memory, calls solve, and reads the patch back.
// The answer is trusted only if its header names the case's own line
// counts; anything off — a failed instantiation, a failed allocation, a
// zero-length answer, a header that does not match — falls back to solve.js,
// the pure-JS solver, which answers every case itself. The entry always
// answers.
import { readFileSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { setFlagsFromString } from 'node:v8';
import { WASM_BASE64 } from './wasm.mjs';

// V8's incremental marking off, set before solve.js is imported so all of its
// work runs under it (the house baseline runs with --no-incremental-marking,
// and an entry may tune V8's flags the same way).
setFlagsFromString('--no-incremental-marking');

/** solve.js, imported by its URL (a .js module carries no types) and typed by its contract. */
const { run: jsRun } = (await import(new URL('./solve.js', import.meta.url).href)) as { run: (input: unknown) => unknown };

const enc = new TextEncoder();
const dec = new TextDecoder();

/** The WASM module's exports once instantiated, or null when it could not be. */
let wasm: {
  memory: WebAssembly.Memory;
  alloc: (n: number) => number;
  solve: (oldPtr: number, oldLen: number, newPtr: number, newLen: number) => number;
  out_ptr: () => number;
} | null = null;
try {
  const { instance } = await WebAssembly.instantiate(Buffer.from(WASM_BASE64, 'base64'), {});
  wasm = instance.exports as typeof wasm;
} catch {
  wasm = null;
}

/** A text's line count, the vendor's rule: cut after every "\n", a last line
 *  with no "\n" counts too, the empty text has none. split() is native, so
 *  this is cheap even on megabyte texts. */
function countLines(text: string): number {
  if (text.length === 0) return 0;
  const parts = text.split('\n');
  return text.charCodeAt(text.length - 1) === 10 ? parts.length - 1 : parts.length;
}

/** One case through the WASM solver. Throws on anything off, so the caller
 *  can fall back to solve.js. */
function runWasm(input: { old: string; new: string }): string {
  const w = wasm!;
  // Write each text straight into linear memory with encodeInto (no
  // intermediate copy). UTF-8 is at most 3 bytes per UTF-16 code unit, so
  // 3x the string length always fits; encodeInto reports the bytes written.
  const oldCap = Math.max(1, 3 * input.old.length);
  const newCap = Math.max(1, 3 * input.new.length);
  // alloc is a bump allocator: it only moves forward and grows the memory
  // in large chunks when it must, so these two allocations are pointer
  // bumps; the memory is never freed between cases, which is what makes
  // repeated calls cheap.
  const oldPtr = w.alloc(oldCap);
  const newPtr = w.alloc(newCap);
  if (!oldPtr || !newPtr) throw new Error('wasm alloc failed');
  const oldWritten = enc.encodeInto(input.old, new Uint8Array(w.memory.buffer, oldPtr, oldCap)).written;
  const newWritten = enc.encodeInto(input.new, new Uint8Array(w.memory.buffer, newPtr, newCap)).written;
  const len = w.solve(oldPtr, oldWritten, newPtr, newWritten);
  if (len === 0) throw new Error('wasm solve failed');
  // Fresh view: the buffer may have grown (and detached) on alloc/solve.
  const out = dec.decode(new Uint8Array(w.memory.buffer, w.out_ptr(), len));
  // Sanity: the header must name this case's line counts. A WASM answer
  // that does not is never trusted.
  const n = countLines(input.old);
  const m = countLines(input.new);
  if (!out.startsWith(`makefun-diff/1 old=${n} new=${m} `)) {
    throw new Error('wasm answer failed the header check');
  }
  return out;
}

/** One case: the WASM solver first, solve.js whenever it cannot answer. */
function run(input: unknown): unknown {
  if (
    wasm !== null &&
    input !== null &&
    typeof input === 'object' &&
    typeof (input as { old: unknown }).old === 'string' &&
    typeof (input as { new: unknown }).new === 'string'
  ) {
    try {
      return runWasm(input as { old: string; new: string });
    } catch {
      // Fall through to solve.js below.
    }
  }
  return jsRun(input);
}

const INPUT_DIR = process.env.MAKEFUN_INPUT_DIR ?? '/input';
const OUTPUT_DIR = process.env.MAKEFUN_OUTPUT_DIR ?? '/output';

const cases = JSON.parse(readFileSync(join(INPUT_DIR, 'cases.json'), 'utf8')) as { id: string; input: unknown }[];
const answers: unknown[] = [];
for (const c of cases) answers.push(run(c.input));
writeFileSync(join(OUTPUT_DIR, 'answers.json'), JSON.stringify(answers));
