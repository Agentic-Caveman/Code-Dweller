import { motion, useReducedMotion, type HTMLMotionProps } from "framer-motion";
import type { ReactNode } from "react";

export function PopMotion({
  children,
  className = "",
  ...props
}: {
  children: ReactNode;
} & HTMLMotionProps<"div">) {
  const reduced = useReducedMotion();
  return (
    <motion.div
      {...props}
      initial={reduced ? false : { opacity: 0, y: 4 }}
      animate={{ opacity: 1, y: 0 }}
      exit={reduced ? { opacity: 0 } : { opacity: 0, y: 4 }}
      transition={reduced ? { duration: 0 } : { duration: 0.12, ease: "easeOut" }}
      className={className}
    >
      {children}
    </motion.div>
  );
}
