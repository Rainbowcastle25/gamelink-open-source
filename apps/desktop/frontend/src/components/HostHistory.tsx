import { BellOff, BellRing, Gamepad2, Info, KeyRound, Pencil, Plus, ShieldCheck, ShieldOff, Trash2, type LucideIcon } from "lucide-react";
import { useEffect, useState } from "react";
import type { Backend } from "../lib/backend";
import { sameData } from "../lib/format";
import type { HostActivity } from "../lib/types";
import { useVisible } from "../lib/useVisible";
import { Button } from "./Button";
import { Timestamp } from "./Timestamp";

const ICONS: Record<string, { icon: LucideIcon; cls: string }> = {
  added: { icon: Plus, cls: "text-faint" },
  removed: { icon: Trash2, cls: "text-faint" },
  rotated: { icon: KeyRound, cls: "text-accent" },
  requested: { icon: BellRing, cls: "text-warn" },
  dismissed: { icon: BellOff, cls: "text-muted" },
  approved: { icon: ShieldCheck, cls: "text-accent" },
  renamed: { icon: Pencil, cls: "text-faint" },
  revoked: { icon: ShieldOff, cls: "text-danger" },
  connected: { icon: Gamepad2, cls: "text-ok" },
};

const POLL_MS = 5000;
const SHORT = 8;
/** Places that the short list keeps for each group. */
const KEPT = 2;

/** Strangers can cause the first group, so it must not hide the others. */
function group(kind: string): "requests" | "play" | "changes" {
  if (kind === "requested" || kind === "dismissed") return "requests";
  return kind === "connected" ? "play" : "changes";
}

/** The newest entries, with some of every group. `entries` are newest first. */
function shorten(entries: HostActivity[]): HostActivity[] {
  const seen = { requests: 0, play: 0, changes: 0 };
  const kept = new Set(entries.filter((entry) => ++seen[group(entry.kind)] <= KEPT));
  for (const entry of entries) {
    if (kept.size >= SHORT) break;
    kept.add(entry);
  }
  return entries.filter((entry) => kept.has(entry));
}

/** Both hosts' records, newest first. One that cannot be read keeps its last answer. */
function useHostActivity(backend: Backend): HostActivity[] | undefined {
  const [local, setLocal] = useState<HostActivity[]>();
  const [linked, setLinked] = useState<HostActivity[]>([]);
  const visible = useVisible();

  useEffect(() => {
    if (!visible) return;
    let stopped = false;
    let timeout: number | undefined;
    async function poll() {
      const [here, node] = await Promise.allSettled([backend.hostedActivity(), backend.linkedActivity()]);
      if (stopped) return;
      if (here.status === "fulfilled") setLocal((previous) => sameData(previous, here.value) ? previous : here.value);
      if (node.status === "fulfilled" && node.value) {
        const { value } = node;
        setLinked((previous) => sameData(previous, value) ? previous : value);
      }
      timeout = window.setTimeout(() => void poll(), POLL_MS);
    }
    void poll();
    return () => {
      stopped = true;
      window.clearTimeout(timeout);
    };
  }, [backend, visible]);

  return local && [...local, ...linked].sort((a, b) => Date.parse(b.time) - Date.parse(a.time));
}

/** Who asked to join, was let in or removed, and played on the games shared from here. */
export function HostHistory({ backend }: { backend: Backend }) {
  const entries = useHostActivity(backend);
  const [all, setAll] = useState(false);
  if (!entries) return null;
  const shown = all ? entries : shorten(entries);

  return (
    <section aria-labelledby="host-history" className="rounded-xl border border-line bg-surface p-5">
      <h2 id="host-history" className="font-semibold">Hosting history</h2>
      {shown.length === 0 ? (
        <p className="mt-3 text-sm text-muted">Nothing yet. This list shows who asks to join your games, who you approve or remove, and when they play.</p>
      ) : (
        <ul className="mt-3 space-y-3">
          {shown.map((entry, i) => {
            const { icon: Icon, cls } = ICONS[entry.kind] ?? { icon: Info, cls: "text-faint" };
            return (
              <li key={`${entry.time}-${entry.kind}-${i}`} className="flex gap-3">
                <Icon className={`mt-0.5 size-4 shrink-0 ${cls}`} aria-hidden />
                <div className="min-w-0">
                  <p className="text-[13px] leading-snug [overflow-wrap:anywhere]">{entry.message}</p>
                  <p className="mt-0.5 text-xs text-faint"><Timestamp value={entry.time} /></p>
                </div>
              </li>
            );
          })}
        </ul>
      )}
      {entries.length > SHORT && (
        <Button size="sm" variant="ghost" className="mt-3" aria-expanded={all} onClick={() => setAll(!all)}>
          {all ? "Show less" : `Show all ${entries.length}`}
        </Button>
      )}
    </section>
  );
}
