/**
 * Streaming thinking tail-window: while the model is reasoning, the panel
 * only needs the END of the accumulated text (a monotonically growing
 * string). Rendering the full accumulated text each frame makes React
 * reconcile a pre proportional to everything streamed so far — on long
 * thinking runs the per-frame cost grows linearly and the UI appears to
 * crawl. The tail window caps the per-frame DOM at a constant size.
 *
 * Stable prefix: once `TAIL_CHARS` is exceeded, everything before the
 * window is never shown again while streaming (the full text is rendered
 * once, as Markdown, when the stream finishes). The cut point is snapped
 * to a line boundary when one is nearby so the visible tail never starts
 * mid-word.
 */

/** Visible tail size while streaming. */
export const TAIL_CHARS = 2000;
/** Search window for a nearby newline to snap the cut to. */
const SNAP_CHARS = 120;

export interface ThinkingTail {
  /** Characters elided from the front (0 = full text shown). */
  clipped: number;
  /** The text to render. */
  text: string;
}

export function thinkingTail(text: string): ThinkingTail {
  if (text.length <= TAIL_CHARS) return { clipped: 0, text };
  let start = text.length - TAIL_CHARS;
  // Prefer a line boundary near the cut so the visible tail starts at a
  // fresh line; otherwise snap forward to the next whitespace so we don't
  // start mid-word. If the region is a no-whitespace blob, keep the hard cut.
  const snapEnd = Math.min(start + SNAP_CHARS, text.length);
  const newline = text.indexOf("\n", start);
  if (newline !== -1 && newline < snapEnd) {
    start = newline + 1;
  } else {
    const cut = text.slice(start, snapEnd);
    const offset = cut.search(/\s/);
    if (offset > 0) start = start + offset + 1;
  }
  if (start >= text.length) start = Math.max(0, text.length - TAIL_CHARS);
  return { clipped: start, text: text.slice(start) };
}
