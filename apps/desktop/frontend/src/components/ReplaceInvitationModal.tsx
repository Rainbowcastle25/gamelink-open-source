import { useState } from "react";
import { Button } from "./Button";
import { Field, inputCls } from "./Field";
import { Modal } from "./Modal";

const LIFETIMES = [
  { hours: null, label: "Until you replace it" },
  { hours: 24, label: "For 1 day" },
  { hours: 7 * 24, label: "For 7 days" },
  { hours: 30 * 24, label: "For 30 days" },
];

export function ReplaceInvitationModal({ game, busy, error, onReplace, onClose }: {
  game: string;
  busy: boolean;
  error: string;
  onReplace: (expiresInHours: number | null) => void;
  onClose: () => void;
}) {
  const [choice, setChoice] = useState(0);
  const { hours } = LIFETIMES[choice];
  return (
    <Modal title={`Replace the invitation for ${game}`} width="max-w-md" onClose={() => { if (!busy) onClose(); }} footer={
      <>
        <Button variant="ghost" data-autofocus disabled={busy} onClick={onClose}>Cancel</Button>
        <Button variant="danger" loading={busy} onClick={() => onReplace(hours)}>Replace invitation</Button>
      </>
    }>
      <div className="space-y-4">
        <p className="text-sm leading-relaxed">The current invitation stops working and anyone who is playing is disconnected. Approved devices stay approved, but your friends must import the new invitation to join again.</p>
        <Field label="The new invitation works" hint={hours === null ? undefined : "When that time is over, nobody can play until you replace the invitation again."}>
          {({ id, describedBy }) => (
            <select id={id} aria-describedby={describedBy} className={inputCls} value={choice} disabled={busy} onChange={(e) => setChoice(Number(e.target.value))}>
              {LIFETIMES.map((lifetime, i) => <option key={lifetime.label} value={i}>{lifetime.label}</option>)}
            </select>
          )}
        </Field>
        {error && <p role="alert" className="text-sm text-danger">{error}</p>}
      </div>
    </Modal>
  );
}
