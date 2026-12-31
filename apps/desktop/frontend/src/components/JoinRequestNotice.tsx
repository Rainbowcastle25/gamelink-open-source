import { UserPlus } from "lucide-react";
import { useNav } from "../lib/nav";
import { Button } from "./Button";

export const joinRequestCount = (n: number) => (n === 1 ? "1 join request" : `${n} join requests`);

/** Tells the host that someone is waiting, wherever the hosted game is shown. */
export function JoinRequestNotice({ count, game }: { count: number; game: string }) {
  const { go } = useNav();
  if (count === 0) return null;
  return (
    <div className="flex w-full flex-wrap items-center justify-between gap-2 rounded-lg border border-accent/25 bg-accent/8 px-3 py-2">
      <p className="flex items-center gap-2 text-[13px] font-medium text-accent">
        <UserPlus className="size-4 shrink-0" aria-hidden />
        {joinRequestCount(count)}
      </p>
      <Button size="sm" variant="primary" aria-label={`Review join requests for ${game}`} onClick={() => go("people")}>
        Review
      </Button>
    </div>
  );
}
