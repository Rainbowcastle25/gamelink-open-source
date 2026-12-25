import { formatDateTime } from "../lib/format";
import { useNow } from "../lib/useNow";

/** Says until when friends can use a game's invitation, if it ends at all. */
export function InvitationExpiry({ expiresAt }: { expiresAt?: string | null }) {
  const now = useNow();
  if (!expiresAt) return null;
  return Date.parse(expiresAt) <= now
    ? <p className="mt-1 text-[13px] text-warn">The invitation expired {formatDateTime(expiresAt)}. Replace it so that friends can play again.</p>
    : <p className="mt-1 text-xs text-muted">The invitation works until {formatDateTime(expiresAt)}.</p>;
}
