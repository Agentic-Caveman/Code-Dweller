import { useEffect, useRef, useState } from "react";
import { HelpCircle } from "lucide-react";
import {
  respondAskUser,
} from "../ipc/askUser";
import {
  activeAskUserQuestionForSession,
  ensureAskUserSubscription,
  hydratePendingAskUserQuestions,
  useAskUserStore,
} from "../stores/askUserStore";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";
import { releaseOverlayFocus } from "../lib/overlayFocus";

/**
 * The generic ask-user prompt. The model asked a question with 2-3 choices;
 * the app-owned free-text "Other" option is always appended and can never be
 * removed or renamed by the model. Answering resolves the question — it
 * grants no permission by itself; any authorization still goes through the
 * permission broker.
 */
export function AskUserPrompt() {
  const chatStore = useChatHistoryStoreForSurface();
  const sessionId = chatStore((state) => state.sessionId);
  const activeQuestion = useAskUserStore((state) =>
    activeAskUserQuestionForSession(state, sessionId),
  );
  const resolve = useAskUserStore((state) => state.resolve);

  useEffect(() => {
    if (!sessionId) return;
    let cancelled = false;
    let retryTimer: number | null = null;

    const connectAndHydrate = async () => {
      let subscribed = false;
      let hydrated = false;
      try {
        await ensureAskUserSubscription();
        subscribed = true;
      } catch {
        // Retry below. The backend pending registry remains the source of truth.
      }
      try {
        await hydratePendingAskUserQuestions(sessionId);
        hydrated = true;
      } catch {
        // Retry below. A missed event is recoverable once hydration succeeds.
      }
      if (!cancelled && (!subscribed || !hydrated)) {
        retryTimer = window.setTimeout(() => void connectAndHydrate(), 1000);
      }
    };

    void connectAndHydrate();
    return () => {
      cancelled = true;
      if (retryTimer !== null) window.clearTimeout(retryTimer);
    };
  }, [sessionId]);

  if (!sessionId || !activeQuestion) return null;

  return <AskUserCard key={activeQuestion.questionId} question={activeQuestion} resolve={resolve} />;
}

function AskUserCard({
  question,
  resolve,
}: {
  question: { questionId: string; question: string; choices: string[] };
  resolve: (questionId: string) => void;
}) {
  const [otherText, setOtherText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const otherInputRef = useRef<HTMLInputElement>(null);

  const answer = async (text: string, choiceIndex: number | null) => {
    if (busy) return;
    // The selected button/input is about to be disabled and then unmounted.
    releaseOverlayFocus("[data-ask-user-question-id]");
    setBusy(true);
    setError(null);
    try {
      await respondAskUser({
        questionId: question.questionId,
        answer: text,
        choiceIndex,
      });
      resolve(question.questionId);
    } catch (respondError) {
      setError(String(respondError));
      setBusy(false);
    }
  };

  return (
    <div
      className="absolute bottom-[calc(1.75rem+132px)] left-[var(--chat-reflow-left)] right-[var(--chat-reflow-right)] z-[66] flex justify-center px-[clamp(12px,3vw,48px)] transition-[left,right] duration-200 ease-in-out"
      role="presentation"
    >
      <section
        className="w-full min-w-0 max-w-[760px] rounded-[var(--r-lg)] border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[var(--glass-bg-strong)] p-4 shadow-[0_12px_48px_rgba(0,0,0,0.5)] backdrop-blur-[40px]"
        data-ask-user-question-id={question.questionId}
        role="dialog"
        aria-label="Agent question"
      >
        <div className="mb-4 flex items-center gap-3">
          <span className="flex h-9 w-9 items-center justify-center rounded-panel border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(var(--mode-accent-rgb),0.08)] text-[var(--accent-gold)]">
            <HelpCircle size={16} aria-hidden />
          </span>
          <div className="min-w-0 flex-1">
            <div className="mono text-meta font-semibold uppercase tracking-[1.4px] text-[var(--status-amber)]">
              The agent is asking you
            </div>
            <p className="m-0 break-words text-display font-semibold leading-[1.35] text-[var(--text-primary)]">
              {question.question}
            </p>
          </div>
        </div>
        <div className="grid gap-2">
          {question.choices.map((choice, index) => (
            <button
              key={`${question.questionId}:choice:${index}`}
              type="button"
              className="rounded-control border border-[rgba(var(--mode-accent-rgb),0.22)] bg-[rgba(var(--mode-accent-rgb),0.08)] px-3 py-2 text-left text-ui text-[var(--text-primary)] hover:bg-[rgba(var(--mode-accent-rgb),0.14)] disabled:opacity-50"
              disabled={busy}
              onClick={() => void answer(choice, index)}
            >
              {choice}
            </button>
          ))}
          <div className="mt-1 flex gap-2">
            <input
              ref={otherInputRef}
              className="min-w-0 flex-1 rounded-control border border-[var(--border-subtle)] bg-[var(--surface-input)] px-3 py-2 text-ui text-[var(--text-primary)] outline-none"
              type="text"
              placeholder="Other…"
              value={otherText}
              disabled={busy}
              aria-label="Other answer"
              onChange={(event) => setOtherText(event.target.value)}
              onKeyDown={(event) => {
                if (event.key === "Enter" && otherText.trim()) {
                  void answer(otherText.trim(), null);
                }
              }}
            />
            <button
              type="button"
              className="rounded-control border border-[rgba(var(--mode-accent-rgb),0.3)] bg-[rgba(var(--mode-accent-rgb),0.12)] px-4 py-2 text-ui font-semibold text-[var(--text-primary)] disabled:opacity-50"
              disabled={busy || !otherText.trim()}
              onClick={() => void answer(otherText.trim(), null)}
            >
              Reply
            </button>
          </div>
        </div>
        {error ? (
          <p className="mt-3 text-ui text-[var(--status-red)]" role="alert">
            {error}
          </p>
        ) : null}
      </section>
    </div>
  );
}
