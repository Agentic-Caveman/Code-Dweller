import { resolveSlashCommand } from "./slashCommands";

/** Classification shares the command registry. A command that starts a model
 * turn never jumps the conversation queue, even if it begins with a slash. */
export function classifyBridgeDispatch(text: string): "control" | "conversation" {
  const command = resolveSlashCommand(text.trim().split(/\s+/, 1)[0]);
  return command?.metadata.modelTurn === "never" && command.metadata.transports.includes("bridge")
    ? "control" : "conversation";
}

/** Control actions must never await the turn they are meant to release. */
export function createBridgeDispatcher<T>(
  key: (payload: T) => string,
  classify: (payload: T) => "control" | "conversation",
  dispatch: (payload: T, control: boolean) => Promise<void>,
  onError: (error: unknown) => void,
) {
  const queues = new Map<string, Promise<void>>();
  return (payload: T): Promise<void> => {
    if (classify(payload) === "control") return dispatch(payload, true).catch(onError);
    const conversation = key(payload);
    const next = (queues.get(conversation) ?? Promise.resolve())
      .then(() => dispatch(payload, false)).catch(onError);
    queues.set(conversation, next);
    void next.finally(() => {
      if (queues.get(conversation) === next) queues.delete(conversation);
    });
    return next;
  };
}
