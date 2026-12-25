import { useId, useState } from "react";
import { shortKey } from "../lib/format";
import type { HostedDevice } from "../lib/types";
import { Button } from "./Button";
import { Field, inputCls } from "./Field";
import { Modal } from "./Modal";

export function RenameDeviceModal({ device, game, busy, error, onRename, onClose }: {
  device: HostedDevice;
  game: string;
  busy: boolean;
  error: string;
  onRename: (label: string) => void;
  onClose: () => void;
}) {
  const form = useId();
  const [label, setLabel] = useState(device.label);
  return (
    <Modal title="Rename device" width="max-w-md" onClose={() => { if (!busy) onClose(); }} footer={
      <>
        <Button variant="ghost" disabled={busy} onClick={onClose}>Cancel</Button>
        <Button type="submit" form={form} variant="primary" loading={busy}>Save name</Button>
      </>
    }>
      <form id={form} onSubmit={(e) => {
        e.preventDefault();
        if (!busy) onRename(label.trim());
      }}>
        <Field label="Name" hint={`Only you see this name for ${shortKey(device.publicKey)} on ${game}. Its access does not change.`} error={error}>
          {({ id, describedBy }) => <input id={id} aria-describedby={describedBy} data-autofocus className={inputCls} value={label} onChange={(e) => setLabel(e.target.value)} disabled={busy} maxLength={64} autoComplete="off" />}
        </Field>
      </form>
    </Modal>
  );
}
