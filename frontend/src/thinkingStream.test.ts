import { TAIL_CHARS, thinkingTail } from "./thinkingStream.ts";

function assert(condition: boolean, message: string): asserts condition {
  if (!condition) throw new Error(`thinkingStream invariant failed: ${message}`);
}

// Short text: full render, nothing clipped.
const short = thinkingTail("short text");
assert(short.clipped === 0, "short text clips nothing");
assert(short.text === "short text", "short text renders verbatim");

// Exactly the tail limit: full render.
const exact = "x".repeat(TAIL_CHARS);
assert(thinkingTail(exact).clipped === 0, "text at the limit clips nothing");

// One char over: no whitespace to snap to, so the hard cut keeps exactly
// TAIL_CHARS visible (clipped = TAIL_CHARS when text = TAIL_CHARS + 1).
const over = thinkingTail("y".repeat(TAIL_CHARS + 1));
assert(over.text.length === TAIL_CHARS, `hard cut keeps the window, got ${over.text.length}`);
assert(over.clipped === 1, `one over limit clips 1, got ${over.clipped}`);

// Long text: constant window, monotonically growing text.
const text = "line\n".repeat(1200); // 6000 chars
const tail = thinkingTail(text);
assert(tail.text.length <= TAIL_CHARS, `tail is bounded, got ${tail.text.length}`);
assert(tail.clipped + tail.text.length === text.length, "clipped + tail = total");
assert(tail.text.endsWith("\n"), "tail ends at the end of the text");
assert(!tail.text.startsWith("e"), `tail snaps to a line boundary, starts with ${JSON.stringify(tail.text.slice(0, 8))}`);

// Growth is monotonic: streaming longer text never shows older content.
const grown = "line\n".repeat(1300);
const tail2 = thinkingTail(grown);
assert(tail2.text.length <= TAIL_CHARS, "grown tail is bounded");
assert(tail2.clipped > tail.clipped, "clipped grows with the stream");

// Continuity: the tail of the grown text is the suffix of the old tail's
// source (no reordering, no duplicated content).
assert(grown.endsWith(tail2.text), "tail is a true suffix of the source");

// No-whitespace blob longer than the snap window: still bounded and
// suffix-correct (falls back to the hard cut).
const blob = "a".repeat(TAIL_CHARS + 500);
const blobTail = thinkingTail(blob);
assert(blobTail.text.length <= TAIL_CHARS, "blob tail is bounded");
assert(blob.endsWith(blobTail.text), "blob tail is a suffix");
assert(blobTail.clipped >= 500, "blob clips at least the overage");

// Empty and whitespace-only inputs.
assert(thinkingTail("").text === "" && thinkingTail("").clipped === 0, "empty text is empty");
const ws = thinkingTail(" ".repeat(TAIL_CHARS + 10));
assert(ws.text.length <= TAIL_CHARS, "whitespace-only tail is bounded");

console.log("thinkingStream.test.ts — all checks passed");
