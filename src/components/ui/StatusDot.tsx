import { motion } from "framer-motion";
import { toneVar, type Tone } from "./tones";

/// The small glowing status indicator used across chips, menus and pills.
/// Shared so every surface renders identical mode/status dots; extracted from
/// App.tsx when the permissions chip became a real component.
export function StatusDot({ tone = "green", pulse = false, size = 6, dim = false }: { tone?: Tone; pulse?: boolean; size?: number; dim?: boolean }) {
  return (
    <motion.span
      className="inline-block shrink-0 rounded-full"
      animate={pulse ? { opacity: [1, 0.45, 1] } : undefined}
      transition={pulse ? { duration: 2, repeat: Infinity, ease: "easeInOut" } : undefined}
      style={{
        width: size,
        height: size,
        background: toneVar[tone],
        boxShadow: dim ? "none" : `0 0 ${size}px ${toneVar[tone]}`,
        opacity: dim ? 0.22 : 1,
      }}
    />
  );
}
