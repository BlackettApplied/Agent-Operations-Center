import type { AttentionKind } from "@aoc/protocol";
import type { ReactNode } from "react";

function Icon({ children }: { children: ReactNode }) {
  return (
    <svg viewBox="0 0 24 24" aria-hidden="true">
      {children}
    </svg>
  );
}

export function BeaconIcon() {
  return (
    <Icon>
      <circle className="f" cx="12" cy="12" r="3.6" />
      <circle cx="12" cy="12" r="8.6" />
    </Icon>
  );
}

export function PermissionIcon() {
  return (
    <Icon>
      <path d="M12 3l7.5 3v5.2c0 4.6-3.1 8.4-7.5 9.8-4.4-1.4-7.5-5.2-7.5-9.8V6L12 3z" />
      <path d="M8.8 12.2l2.3 2.3 4.2-4.6" />
    </Icon>
  );
}

export function PlaytestIcon() {
  return (
    <Icon>
      <rect x="2.2" y="6.8" width="19.6" height="11.4" rx="5.7" />
      <path d="M7.6 10.4v4.2M5.5 12.5h4.2" />
      <circle className="f" cx="15" cy="14" r="1.05" />
      <circle className="f" cx="17.9" cy="11.2" r="1.05" />
    </Icon>
  );
}

export function ReviewIcon() {
  return (
    <Icon>
      <path d="M2.5 12c1.6-3 5-6 9.5-6s7.9 3 9.5 6c-1.6 3-5 6-9.5 6s-7.9-3-9.5-6z" />
      <circle cx="12" cy="12" r="2.8" />
    </Icon>
  );
}

export function AuthIcon() {
  return (
    <Icon>
      <circle cx="8.2" cy="12" r="4.2" />
      <path d="M12.4 12h8.6M17.5 12v3M20 12v2.2" />
    </Icon>
  );
}

export function InputIcon() {
  return (
    <Icon>
      <path d="M4 5.5h16a1.5 1.5 0 0 1 1.5 1.5v8.5A1.5 1.5 0 0 1 20 17H9l-4.5 3.5V17H4a1.5 1.5 0 0 1-1.5-1.5V7A1.5 1.5 0 0 1 4 5.5z" />
      <path d="M8 11.2h8" />
    </Icon>
  );
}

export function TurnDoneIcon() {
  return (
    <Icon>
      <path d="M9.5 9.5l-4.5 4.5 4.5 4.5" />
      <path d="M5 14h10a4 4 0 0 0 4-4V5.5" />
    </Icon>
  );
}

export function WorkingIcon() {
  return (
    <Icon>
      <path d="M2.5 12h4.3l2.7-7 4.5 14 2.8-7h4.7" />
    </Icon>
  );
}

export function IdleIcon() {
  return (
    <Icon>
      <circle cx="12" cy="12" r="8.2" />
      <path d="M8.5 12h7" />
    </Icon>
  );
}

export function FinishedIcon() {
  return (
    <Icon>
      <circle cx="12" cy="12" r="8.2" />
      <path d="M8.4 12.2l2.4 2.4 4.8-5.1" />
    </Icon>
  );
}

export function MachineIcon() {
  return (
    <Icon>
      <rect x="3" y="4.5" width="18" height="12" rx="1.8" />
      <path d="M8 20.5h8M12 16.5v4" />
    </Icon>
  );
}

export function SlidersIcon() {
  return (
    <Icon>
      <path d="M4 7h10M18 7h2M4 17h4M12 17h8" />
      <circle cx="16" cy="7" r="2" />
      <circle cx="10" cy="17" r="2" />
    </Icon>
  );
}

export function SoundOnIcon() {
  return (
    <Icon>
      <path d="M4 9.5h3.6L12.5 5.5v13l-4.9-4H4a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z" />
      <path d="M16 9a4.2 4.2 0 0 1 0 6" />
      <path d="M18.6 6.6a7.6 7.6 0 0 1 0 10.8" />
    </Icon>
  );
}

export function SoundOffIcon() {
  return (
    <Icon>
      <path d="M4 9.5h3.6L12.5 5.5v13l-4.9-4H4a1 1 0 0 1-1-1v-3a1 1 0 0 1 1-1z" />
      <path d="M16.2 9.2l5 5.6M21.2 9.2l-5 5.6" />
    </Icon>
  );
}

export function PendingMachineIcon() {
  return (
    <Icon>
      <rect x="3" y="4.5" width="18" height="12" rx="1.8" />
      <path d="M8 20.5h8M12 16.5v4" />
      <path d="M12 8.2v4.6M9.7 10.5h4.6" />
    </Icon>
  );
}

export function ArrowLeftIcon() {
  return (
    <Icon>
      <path d="M19 12H5" />
      <path d="M11 6l-6 6 6 6" />
    </Icon>
  );
}

export function RefreshIcon() {
  return (
    <Icon>
      <path d="M20 12a8 8 0 1 1-2.3-5.6" />
      <path d="M20 4.5v4.3h-4.3" />
    </Icon>
  );
}

export function EyeOffIcon() {
  return (
    <Icon>
      <path d="M3.5 3.5l17 17" />
      <path d="M10.3 6.2c.55-.1 1.1-.2 1.7-.2 4.5 0 7.9 3 9.5 6-.5.9-1.2 1.9-2.1 2.8" />
      <path d="M6.6 7.5c-1.8 1.2-3.2 2.9-4.1 4.5 1.6 3 5 6 9.5 6 1.5 0 2.9-.3 4.1-.9" />
      <path d="M9.9 10a2.9 2.9 0 0 0 4.1 4.1" />
    </Icon>
  );
}

export function LastKnownIcon() {
  return (
    <Icon>
      <path d="M3.6 12a8.4 8.4 0 1 0 2.7-6.2" />
      <path d="M3.6 4.3v4.2h4.2" />
      <path d="M12 7.6V12l3 2" />
    </Icon>
  );
}

export function MachineOffIcon() {
  return (
    <Icon>
      <rect x="3" y="4" width="18" height="12.5" rx="1.8" />
      <path d="M8 20.5h8M12 16.5v4" />
      <path d="M9.6 7.9l4.8 4.8M14.4 7.9l-4.8 4.8" />
    </Icon>
  );
}

export function StreamOffIcon() {
  return (
    <Icon>
      <path d="M3 3l18 18" />
      <path d="M8.6 16.3a5 5 0 0 1 6.2-.5" />
      <path d="M5.2 12.8a10 10 0 0 1 4.3-2.5" />
      <path d="M13.6 10a10 10 0 0 1 5.2 2.8" />
      <path d="M1.9 9.2a15 15 0 0 1 4-2.8" />
      <path d="M10.2 5.1a15 15 0 0 1 11.9 4.1" />
      <circle className="f" cx="12" cy="19.8" r="1.2" />
    </Icon>
  );
}

export function ConfirmedIcon() {
  return (
    <Icon>
      <circle cx="12" cy="12" r="8.8" />
      <path d="M8 12.3l2.7 2.7 5.3-5.6" />
    </Icon>
  );
}

export function InferredIcon() {
  return (
    <Icon>
      <circle cx="12" cy="12" r="8.8" strokeDasharray="2.6 2.9" />
      <path d="M7.8 13c1.4-2.3 2.8-2.3 4.2 0s2.8 2.3 4.2 0" />
    </Icon>
  );
}

export function ConnectIcon() {
  return (
    <Icon>
      <path d="M7 17L17 7" />
      <path d="M8.5 7H17v8.5" />
    </Icon>
  );
}

/** Points down; a collapsed tier turns it to point right. */
export function ChevronIcon() {
  return (
    <Icon>
      <path d="M6.5 9.5l5.5 5.5 5.5-5.5" />
    </Icon>
  );
}

export function CopyIcon() {
  return (
    <Icon>
      <rect x="8.5" y="8.5" width="11" height="11" rx="2" />
      <path d="M5.5 15.5h-.5a1.5 1.5 0 0 1-1.5-1.5V5a1.5 1.5 0 0 1 1.5-1.5h9A1.5 1.5 0 0 1 15.5 5v.5" />
    </Icon>
  );
}

export function OkIcon() {
  return (
    <Icon>
      <path d="M5 12.5l4.5 4.5L19 7.5" />
    </Icon>
  );
}

export function CrossIcon() {
  return (
    <Icon>
      <path d="M6 6l12 12M18 6L6 18" />
    </Icon>
  );
}

export function WarnIcon() {
  return (
    <Icon>
      <path d="M12 3.5l9.3 16.5H2.7L12 3.5z" />
      <path d="M12 10v4.5" />
      <circle className="f" cx="12" cy="17.3" r=".9" />
    </Icon>
  );
}

export function AttentionKindIcon({ kind }: { kind: AttentionKind | string }) {
  switch (kind) {
    case "permission":
      return <PermissionIcon />;
    case "playtest":
      return <PlaytestIcon />;
    case "review":
      return <ReviewIcon />;
    case "auth":
      return <AuthIcon />;
    case "input":
      return <InputIcon />;
    case "turn_done":
      return <TurnDoneIcon />;
    default:
      return <BeaconIcon />;
  }
}

export function BellIcon() {
  return (
    <Icon>
      <path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 1.5h-15z" />
      <path d="M10 20.5a2.2 2.2 0 0 0 4 0" />
    </Icon>
  );
}

export function BellOffIcon() {
  return (
    <Icon>
      <path d="M6 16.5V11a6 6 0 0 1 12 0v5.5l1.5 1.5h-15z" />
      <path d="M10 20.5a2.2 2.2 0 0 0 4 0" />
      <path d="M4 4l16 16" />
    </Icon>
  );
}
