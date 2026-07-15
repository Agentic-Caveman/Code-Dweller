// Client-side markdown -> spoken-prose transform for on-demand "Read Aloud".
// Mirrors the intent of the user's /tts skill: strip everything that sounds
// unnatural when read aloud (markdown syntax, code, symbols, URLs) while
// keeping the actual words. This is a heuristic pass — it removes noise and
// makes speech listenable; it does not reword code into description (that is
// what the model-generated Option 1 spoken block is for).

/** Collapse a markdown string into plain prose suitable for TTS. */
export function toSpokenProse(markdown: string): string {
  if (!markdown) return "";
  let text = markdown;

  // Fenced code blocks -> a short spoken placeholder (don't read the code).
  text = text.replace(/```[\s\S]*?```/g, " code block. ");
  text = text.replace(/~~~[\s\S]*?~~~/g, " code block. ");

  // Inline code -> keep the inner words, drop the backticks.
  text = text.replace(/`([^`]+)`/g, "$1");

  // Images ![alt](url) -> alt text (or nothing).
  text = text.replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1");
  // Links [text](url) -> just the visible text.
  text = text.replace(/\[([^\]]+)\]\([^)]*\)/g, "$1");
  // Bare URLs -> "the link".
  text = text.replace(/https?:\/\/[^\s)]+/g, "the link");

  // Headings, blockquotes, list markers, table pipes, horizontal rules.
  text = text.replace(/^\s{0,3}#{1,6}\s+/gm, "");
  text = text.replace(/^\s{0,3}>\s?/gm, "");
  text = text.replace(/^\s*[-*+]\s+/gm, "");
  text = text.replace(/^\s*\d+\.\s+/gm, "");
  text = text.replace(/^\s*\|.*\|\s*$/gm, (row) =>
    row.replace(/\|/g, " ").replace(/^[\s-]+$/g, " "),
  );
  text = text.replace(/^\s*([-*_])\1{2,}\s*$/gm, " ");

  // Emphasis / strikethrough markers.
  text = text.replace(/\*\*([^*]+)\*\*/g, "$1");
  text = text.replace(/\*([^*]+)\*/g, "$1");
  text = text.replace(/__([^_]+)__/g, "$1");
  text = text.replace(/_([^_]+)_/g, "$1");
  text = text.replace(/~~([^~]+)~~/g, "$1");

  // Arrows / operators that don't read naturally.
  text = text
    .replace(/->|=>|::/g, " ")
    .replace(/\s+&&\s+/g, " and ")
    .replace(/\s+\|\|\s+/g, " or ");

  // Collapse whitespace and stray blank lines.
  text = text.replace(/[ \t]{2,}/g, " ");
  text = text.replace(/\n{3,}/g, "\n\n");

  return text.trim();
}
