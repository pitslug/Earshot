// @earshot/ui: React components shared by the desktop app and the Android app.

export * from "./ipc";
export { AppShell } from "./shell/AppShell";
export { suppressBrowserKeys } from "./shell/browserKeys";
export { suppressBrowserMenu } from "./shell/browserMenu";
export { AppRoot } from "./shell/AppRoot";
export type { AppRootProps } from "./shell/AppRoot";
export type { AppShellProps } from "./shell/AppShell";
export { ReadOnlySummary, ReadOnlyTranscript } from "./detail/MeetingDetailView";
export { PhoneRoot, PhoneShell } from "./phone/PhoneShell";
export { SETTINGS_SECTIONS, SettingsView } from "./settings/SettingsView";
export type { SettingsSection, SettingsViewProps } from "./settings/SettingsView";
export {
  EarshotThemeProvider,
  type ThemeChoice,
  usePrefersDark,
  useThemeChoice,
} from "./theme/EarshotThemeProvider";
export { createManualTimer, realTimer } from "./time";
export type { ManualTimer, Timer } from "./time";
