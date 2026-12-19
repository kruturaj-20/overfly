import { Trash2 } from "lucide-react";
import type { ActionLogEntry } from "../types/overfly";

interface ActionTimelineProps {
  entries: ActionLogEntry[];
  onClear: () => void;
}

export function ActionTimeline({ entries, onClear }: ActionTimelineProps) {
  return (
    <aside className="timeline-panel" aria-label="Action timeline">
      <div className="panel-toolbar">
        <span className="panel-heading">Flight log</span>
        <button
          type="button"
          className="tool-chip"
          onClick={onClear}
          disabled={entries.length === 0}
        >
          <Trash2 size={13} aria-hidden="true" />
          Clear
        </button>
      </div>

      <div className="timeline-scroll">
        {entries.length === 0 ? (
          <div className="empty-stage">
            <p className="empty-title">Standing by</p>
            <p className="empty-sub">
              Ask in Guide mode for visual on-screen highlights, or switch to Act mode to automate Windows apps.
            </p>
          </div>
        ) : (
          <ol className="log-list">
            {entries.map((entry) => (
              <li key={entry.id} className={`log-item log-${entry.kind}`}>
                <div className="log-head">
                  <span className="log-title">{entry.title}</span>
                  <span className="log-meta">
                    {entry.latencyMs !== undefined ? `${entry.latencyMs}ms` : entry.timestamp}
                  </span>
                </div>
                {entry.detail && <p className="log-detail">{entry.detail}</p>}
              </li>
            ))}
          </ol>
        )}
      </div>
    </aside>
  );
}
