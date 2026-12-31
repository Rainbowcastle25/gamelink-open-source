import { shortKey } from "../lib/format";
import type { HostedDevice } from "../lib/types";
import { Button } from "./Button";
import { Timestamp } from "./Timestamp";

/** The devices that may join one game. */
export function DeviceList({ devices, busy, onRename, onRevoke }: {
  devices: HostedDevice[];
  busy: boolean;
  onRename: (device: HostedDevice) => void;
  onRevoke: (device: HostedDevice) => void;
}) {
  return (
    <>
      <h4 className="mt-3 text-xs font-semibold text-muted">Approved devices</h4>
      {devices.length === 0 ? <p className="mt-2 text-sm text-muted">No approved devices.</p> : (
        <ul className="mt-1 divide-y divide-line">
          {devices.map((device) => {
            const name = device.label || shortKey(device.publicKey);
            return (
              <li key={device.publicKey} className="flex flex-wrap items-center justify-between gap-2 py-2">
                <div className="min-w-0">
                  <p className="text-sm [overflow-wrap:anywhere]">{device.label || "Unnamed device"} · <code>{shortKey(device.publicKey)}</code></p>
                  <p className="text-xs text-muted">Last connected {device.lastConnected ? <Timestamp value={device.lastConnected} /> : "· No connection recorded"}</p>
                </div>
                <div className="flex gap-1">
                  <Button size="sm" variant="ghost" aria-label={`Rename ${name}`} disabled={busy} onClick={() => onRename(device)}>Rename</Button>
                  <Button size="sm" variant="ghost" aria-label={`Revoke ${name}`} disabled={busy} onClick={() => onRevoke(device)}>Revoke</Button>
                </div>
              </li>
            );
          })}
        </ul>
      )}
    </>
  );
}
