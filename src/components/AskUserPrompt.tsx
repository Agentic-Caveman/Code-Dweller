import { useEffect, useRef, useState } from "react";
import { HelpCircle } from "lucide-react";
import {
  respondAskUser,
} from "../ipc/askUser";
import {
  activeAskUserQuestionForSession,
  ensureAskUserSubscription,
  useAskUserStore,
} from "../stores/askUserStore";
import { useChatHistoryStoreForSurface } from "../stores/chatHistoryContext";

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
    void ensureAskUserSubscription();
  }, []);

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
      className="ask-user-card"
      data-ask-user-question-id={question.questionId}
      role="dialog"
      aria-label="Agent question"
    >
      <div className="ask-user-card-header">
        <HelpCircle size={16} aria-hidden />
        <span>The agent is asking you</span>
      </div>
      <p className="ask-user-card-question">{question.question}</p>
      <div className="ask-user-card-choices">
        {question.choices.map((choice, index) => (
          <button
            key={`${question.questionId}:choice:${index}`}
            type="button"
            disabled={busy}
            onClick={() => void answer(choice, index)}
          >
            {choice}
          </button>
        ))}
        <div className="ask-user-card-other">
          <input
            ref={otherInputRef}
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
            disabled={busy || !otherText.trim()}
            onClick={() => void answer(otherText.trim(), null)}
          >
            Reply
          </button>
        </div>
      </div>
      {error ? (
        <p className="ask-user-card-error" role="alert">
          {error}
        </p>
      ) : null}
    </div>
  );
}
