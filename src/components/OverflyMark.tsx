import type { HudMark } from "../types/overfly";

export type CompanionMood = "idle" | "listening" | "acting" | "done" | "stopped";

interface OverflyMarkProps {
  variant?: HudMark;
  size?: number;
  acting?: boolean;
  className?: string;
}

/**
 * Official Overfly vector brand marks (monochrome, inherits currentColor).
 * Default: `swift-horizon` — monoline swift gliding above a minimal desktop horizon bar.
 */
export function OverflyMark({
  variant = "swift-horizon",
  size = 20,
  acting = false,
  className,
}: OverflyMarkProps) {
  if (variant === "line-swift") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 48 48"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <path
          className={acting ? "swift-wing-glide" : undefined}
          d="M8.5 33.8C18.0 35.0 28.0 31.6 34.2 23.4C36.2 20.7 37.8 18.8 40.2 17.8C37.2 16.6 34.0 14.2 30.4 14.6C27.8 14.9 26.0 16.6 24.8 18.7C21.0 14.4 16.6 11.8 11.4 11.0C13.6 17.6 17.2 22.2 22.6 25.0L10.2 27.4"
          stroke="currentColor"
          strokeWidth="3.1"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }

  if (variant === "horizon-o") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 48 48"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <path
          d="M10.4 20.2A14.2 14.2 0 0 1 37.6 20.2"
          stroke="currentColor"
          strokeWidth="4.2"
          strokeLinecap="round"
        />
        <path
          d="M37.6 27.8A14.2 14.2 0 0 1 10.4 27.8"
          stroke="currentColor"
          strokeOpacity="0.42"
          strokeWidth="4.2"
          strokeLinecap="round"
        />
        <line
          x1="7.2"
          y1="24"
          x2="40.8"
          y2="24"
          stroke="currentColor"
          strokeWidth="3.2"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  if (variant === "orbital-swift") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 48 48"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <path
          d="M38.3 31.6A16.2 16.2 0 1 1 33.3 10.7"
          stroke="currentColor"
          strokeOpacity="0.42"
          strokeWidth="2.8"
          strokeLinecap="round"
        />
        <path
          className={acting ? "swift-wing-glide" : undefined}
          d="M12.6 31.0C20.2 31.5 28.4 28.4 33.6 21.6C35.5 19.2 37.2 17.6 39.8 16.6C36.8 15.6 34.0 13.8 30.8 14.2C28.5 14.5 26.8 16.0 25.8 17.8C22.5 14.2 18.8 12.2 14.5 11.6C16.5 17.0 19.6 20.8 24.0 23.0L14.0 25.2"
          stroke="currentColor"
          strokeWidth="2.8"
          strokeLinecap="round"
          strokeLinejoin="round"
        />
      </svg>
    );
  }

  // Default: swift-horizon
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 48 48"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <path
        className={acting ? "swift-wing-glide" : undefined}
        d="M10.4 27.4C18.4 28.2 27.2 25.2 32.8 18.4C34.6 16.2 36.2 14.6 38.6 13.8C35.8 12.8 33.0 11.0 29.8 11.3C27.5 11.6 25.9 13.0 24.9 14.8C21.6 11.2 17.8 9.2 13.2 8.6C15.2 14.0 18.4 17.8 23.0 20.1L12.2 22.0"
        stroke="currentColor"
        strokeWidth="2.9"
        strokeLinecap="round"
        strokeLinejoin="round"
      />
      <line
        x1="9.5"
        y1="35.6"
        x2="38.5"
        y2="35.6"
        stroke="currentColor"
        strokeOpacity="0.46"
        strokeWidth="3.0"
        strokeLinecap="round"
      />
    </svg>
  );
}

interface MiniCompanionFaceProps {
  size?: number;
  mood?: CompanionMood;
  gazeX?: number;
  gazeY?: number;
  className?: string;
}

/**
 * Smooth minimal monochrome eyes for Option 3 Mini Companion mode (zero pixel blocks, zero neon glow).
 */
export function MiniCompanionFace({
  size = 26,
  mood = "idle",
  gazeX = 0,
  gazeY = 0,
  className,
}: MiniCompanionFaceProps) {
  const gx = Math.max(-2.6, Math.min(2.6, gazeX));
  const gy = Math.max(-2.0, Math.min(2.0, gazeY));

  if (mood === "done") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 32 32"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <path
          d="M6.5 17.6C8.0 14.0 11.6 14.0 13.1 17.6"
          stroke="currentColor"
          strokeWidth="2.5"
          strokeLinecap="round"
        />
        <path
          d="M18.9 17.6C20.4 14.0 24.0 14.0 25.5 17.6"
          stroke="currentColor"
          strokeWidth="2.5"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  if (mood === "stopped") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 32 32"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <line
          x1="7.2"
          y1="16"
          x2="13.2"
          y2="16"
          stroke="currentColor"
          strokeWidth="2.6"
          strokeLinecap="round"
        />
        <line
          x1="18.8"
          y1="16"
          x2="24.8"
          y2="16"
          stroke="currentColor"
          strokeWidth="2.6"
          strokeLinecap="round"
        />
      </svg>
    );
  }

  if (mood === "acting") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 32 32"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <g className="companion-eye-scan">
          <rect x="6.8" y="13.0" width="5.8" height="5.4" rx="2.7" fill="currentColor" />
          <rect x="19.4" y="13.0" width="5.8" height="5.4" rx="2.7" fill="currentColor" />
        </g>
      </svg>
    );
  }

  if (mood === "listening") {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 32 32"
        fill="none"
        className={className}
        aria-hidden="true"
      >
        <g transform={`translate(${gx.toFixed(2)}, ${gy.toFixed(2)})`}>
          <rect className="companion-eye" x="7.4" y="8.6" width="4.8" height="11.2" rx="2.4" fill="currentColor" />
          <rect className="companion-eye" x="19.8" y="8.6" width="4.8" height="11.2" rx="2.4" fill="currentColor" />
        </g>
        <rect x="13.2" y="23.6" width="5.6" height="2.2" rx="1.1" fill="var(--accent-live)" />
      </svg>
    );
  }

  // Calm poised idle monochrome eyes with gentle natural blink
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 32 32"
      fill="none"
      className={className}
      aria-hidden="true"
    >
      <g transform={`translate(${gx.toFixed(2)}, ${gy.toFixed(2)})`}>
        <rect className="companion-eye" x="7.6" y="10.4" width="4.6" height="10.2" rx="2.3" fill="currentColor" />
        <rect className="companion-eye" x="19.8" y="10.4" width="4.6" height="10.2" rx="2.3" fill="currentColor" />
      </g>
    </svg>
  );
}
