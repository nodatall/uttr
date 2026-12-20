import type {
  AppSettings as Settings,
  AudioDevice,
  InstallAccessSnapshot,
} from "@/bindings";
import type { SessionWindowState } from "@/components/workspace/HomeWorkspace";

export type BrowserE2ETestState = {
  settings?: Partial<Settings>;
  defaultSettings?: Partial<Settings>;
  installAccess?: InstallAccessSnapshot;
  audioDevices?: AudioDevice[];
  outputDevices?: AudioDevice[];
  customSounds?: { start: boolean; stop: boolean };
  sessionWindowState?: Partial<SessionWindowState>;
};

declare global {
  interface Window {
    __UTTR_E2E__?: BrowserE2ETestState;
  }
}
