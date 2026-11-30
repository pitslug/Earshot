// @earshot/ui/preview: what the browser preview needs of the mock `Ipc` (T12.54). The desktop app
// loads it with a dynamic `import()` only outside Tauri, so the app's own bundle starts without it.

export { createMockIpc, sampleMeetings } from "./ipc/mock";
export { sampleDetail, samplePersons } from "./ipc/mockDetail";
export { createMockPhoneVault } from "./ipc/mockPhoneVault";
export { createMockPhoneAbout } from "./ipc/mockPhoneAbout";
export { createMockPhoneRecorder } from "./ipc/mockPhoneRecorder";
export { createMockPhoneModels } from "./ipc/mockPhoneModels";
export { createMockPhoneFinish } from "./ipc/mockPhoneFinish";
export { createMockPhoneRecovery } from "./ipc/mockPhoneRecovery";
export { createMockPhoneSummaries } from "./ipc/mockPhoneSummaries";
