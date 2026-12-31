import { TriangleAlert } from "lucide-react";
import { formatDate } from "../lib/format";
import type { SavedServer } from "../lib/types";
import { Button } from "./Button";

/**
 * Asks what to do with an invitation that has the name of a saved server but
 * another key. The sender chooses the name, so only the player can say whether
 * it is the same server.
 */
export function SimilarServers({ similar, busy, onReplace }: { similar: SavedServer[]; busy: boolean; onReplace: (id: string) => void }) {
  return (
    <div className="rounded-lg border border-warn/30 bg-warn/8 px-3.5 py-3 text-[13px] leading-relaxed" role="group" aria-label="Server with the same name">
      <div className="flex items-start gap-2.5 text-[#f6d38a]">
        <TriangleAlert className="mt-0.5 size-4 shrink-0 text-warn" aria-hidden />
        <p>
          You already have a server with this name. If its host told you they made a new invitation, replace the old one, which no longer works. If you are not sure, add it as
          new: anyone can choose this name.
        </p>
      </div>
      <ul className="mt-2 space-y-2">
        {similar.map((s) => (
          <li key={s.id} className="flex flex-wrap items-center justify-between gap-2 pl-6.5">
            <span className="min-w-0 truncate">
              {s.name} <span className="text-muted">· added {formatDate(s.addedAt)}</span>
            </span>
            <Button size="sm" disabled={busy} aria-label={`Replace ${s.name}, added ${formatDate(s.addedAt)}`} onClick={() => onReplace(s.id)}>
              Replace
            </Button>
          </li>
        ))}
      </ul>
    </div>
  );
}
