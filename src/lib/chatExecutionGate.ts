type Release = () => void;

let active = false;
const waiters: Array<() => void> = [];

/** The inference backend and token counter are process-wide. Session stores may
 * be isolated, but model turns must remain serialized until the backend gains
 * native per-session runtimes. */
export async function acquireChatExecutionSlot(): Promise<Release> {
  if (active) {
    await new Promise<void>((resolve) => waiters.push(resolve));
  }
  active = true;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    const next = waiters.shift();
    if (next) next();
    else active = false;
  };
}
