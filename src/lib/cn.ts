import clsx, { type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

/**
 * The app's class merger, taught the project's own font-size scale.
 *
 * tailwind-merge only knows Tailwind's stock utilities. The eight sizes declared
 * in `@theme static` (`text-micro` … `text-display`) are ours, so tailwind-merge
 * filed them under the same group as `text-<color>` and treated a later colour
 * as a conflict — silently deleting the size:
 *
 *   twMerge("text-subhead font-semibold text-[var(--text-primary)]")
 *     -> "font-semibold text-[var(--text-primary)]"
 *
 * That is how assistant answers lost their size: the chat bubble sets
 * `text-subhead` then a colour in the same cn() call, the size was dropped, and
 * the text fell back to the browser's 16px — which, unlike every token in the
 * scale, does not multiply by `--ui-scale`. At scale 1.3 the reasoning block
 * (18.2px, a plain className string that never went through twMerge) rendered
 * visibly LARGER than the answer beside it (16px).
 *
 * Declaring the scale here fixes every call site at once, and keeps size and
 * colour conflicting only with their own kind.
 */
export const cn = extendTailwindMerge({
  extend: {
    classGroups: {
      "font-size": [
        { text: ["micro", "label", "meta", "ui", "body", "subhead", "title", "display"] },
      ],
    },
  },
}) as (...inputs: ClassValue[]) => string;

/** clsx + the configured merge, the shape every local `cn` already had. */
export const cx = (...inputs: ClassValue[]) => cn(clsx(inputs));
