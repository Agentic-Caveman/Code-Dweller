import { describeReasoningBudget, type IpcReasoningBudget } from "../lib/reasoningEfforts";

/** The native numeric thinking-budget control (§2 discovery `native_budget`).
 *
 * A number, never a level menu: no level-to-token mapping exists here and
 * none is ever invented. `selectedValue` is the exact stored value when it is
 * usable for this budget; blank means unset or retained-unavailable, which
 * the caller surfaces beside the explicit Clear. `commit` forwards the raw
 * text — integer validation and pass-through live with the caller's
 * selection state, and nothing here ever snaps to a default. */
export function ReasoningBudgetInput({
  role,
  budget,
  selectedValue,
  commit,
  ariaLabel = "Thinking budget (tokens)",
  inputClassName,
  hintClassName,
}: {
  role: string;
  budget: IpcReasoningBudget | null;
  selectedValue: string;
  commit: (raw: string) => void;
  ariaLabel?: string;
  inputClassName?: string;
  hintClassName?: string;
}) {
  const hint = describeReasoningBudget(budget);
  return (
    <>
      <input
        type="number"
        inputMode="numeric"
        aria-label={ariaLabel}
        data-reasoning-budget-input={role}
        data-composer-reasoning-budget-input={role}
        data-composer-reasoning-effort={selectedValue}
        min={budget?.min}
        max={budget?.max}
        step={1}
        placeholder={hint ?? "tokens"}
        defaultValue={selectedValue}
        onBlur={(event) => commit(event.currentTarget.value)}
        onKeyDown={(event) => {
          if (event.key === "Enter") {
            event.preventDefault();
            commit(event.currentTarget.value);
          }
        }}
        className={inputClassName}
      />
      {hint && <span className={hintClassName}>{hint}</span>}
    </>
  );
}
