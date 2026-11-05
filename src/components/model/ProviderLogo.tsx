import { useEffect, useState, type ReactNode } from "react";
import { useModelControlStore } from "../../stores/modelControlStore";
import clineLogo from "../../assets/cline.svg";

const LOGO_ORG: Record<string, string> = {
  openai: "openai",
  chatgpt: "openai",
  cline: "cline",
  "cline-pass": "cline",
  clinepass: "cline",
  "cline pass": "cline",
  anthropic: "anthropic",
  "claude-subscription": "anthropic",
  xai: "xai",
  google: "googleai",
  openrouter: "openrouter",
};

function initials(label: string): string {
  const words = label.trim().split(/\s+/).filter(Boolean);
  if (words.length === 0) return "?";
  if (words.length === 1) return words[0].slice(0, 2).toUpperCase();
  return `${words[0][0]}${words[words.length - 1][0]}`.toUpperCase();
}

export interface ProviderLogoProps {
  logoKey: string;
  providerLabel: string;
  size?: "sm" | "md" | "icon";
  fallbackText?: string;
  /** Rendered instead of the lettering when no logo resolves. For a set where
   *  misses are the norm rather than the exception — inference hosts, where
   *  roughly half have no brand icon anywhere — the fallback is most of what
   *  the column shows, so it is worth designing rather than defaulting. */
  fallback?: ReactNode;
}

export function ProviderLogo({ logoKey, providerLabel, size = "sm", fallbackText, fallback }: ProviderLogoProps) {
  const logos = useModelControlStore((state) => state.logos);
  const loadLogo = useModelControlStore((state) => state.loadLogo);
  const [failed, setFailed] = useState(false);
  const isLocal = providerLabel === "Local" || logoKey === "local";
  const org = LOGO_ORG[logoKey] ?? (isLocal ? "local" : logoKey);
  const cacheKey = isLocal ? `local:${logoKey}` : `frontier:${org}`;
  const logo = org === "cline" ? clineLogo : logos[cacheKey];

  useEffect(() => {
    setFailed(false);
    if (org === "cline") return;
    if (isLocal && logoKey === "local") return;
    // A local model's key is a brand or a publisher, and both resolve as an
    // organisation — the publisher's avatar is the fallback that gives coverage
    // beyond the curated brand list. Passing it as a "family" instead sent
    // every local model to `huggingface.co/local/avatar`, which is why so many
    // of them fell back to lettering.
    void loadLogo(cacheKey, isLocal ? logoKey : org, isLocal ? undefined : org, isLocal ? undefined : "provider");
  }, [cacheKey, isLocal, loadLogo, logoKey, org]);

  const dimension = size === "icon" ? "h-5 w-5 text-micro" : size === "md" ? "h-6 w-6 text-label" : "h-4 w-4 text-micro";
  return logo && !failed ? (
    <img
      src={logo}
      alt={providerLabel}
      aria-label={providerLabel}
      data-provider-logo={logoKey}
      className={`${dimension} shrink-0 rounded-control object-contain`}
      onError={() => setFailed(true)}
    />
  ) : fallback !== undefined ? (
    <>{fallback}</>
  ) : (
    <span
      role="img"
      aria-label={providerLabel}
      data-provider-logo={logoKey}
      className={`${dimension} inline-flex shrink-0 items-center justify-center rounded-control border border-[rgba(var(--mode-accent-rgb),0.26)] bg-[rgba(var(--mode-accent-rgb),0.1)] font-bold text-[var(--mode-accent)]`}
    >
      {(fallbackText ?? initials(providerLabel)).slice(0, 2).toUpperCase()}
    </span>
  );
}
