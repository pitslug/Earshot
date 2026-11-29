// Playing a voice's sample (T7.3), shared by the desktop's meeting page and the phone's Speakers
// tab (T10.2c): the base64 WAV the `speaker_sample` command answers, played from a `blob:` URL
// (the CSP's `media-src blob:` exists only for it). A speaker whose audio is gone (`null`) joins
// `noAudio`, which the Speakers panel explains with `noAudioNote` ("Audio no longer kept", or
// "Recorded on another device" for a meeting another device recorded, T10.8f).

import { type RefObject, useEffect, useRef, useState } from "react";

export interface SamplePlayer {
  /** The page's hidden `<audio>` element. */
  audioRef: RefObject<HTMLAudioElement | null>;
  /** Speakers whose sample audio is no longer kept. */
  noAudio: ReadonlySet<string>;
  /** Fetches and plays `speaker`'s sample; a failure goes to `onFailed`. */
  play(speaker: string): Promise<void>;
}

/** The sample player of a page: `fetchSample` asks Rust for a speaker's sample. */
export function useSamplePlayer(
  fetchSample: (speaker: string) => Promise<string | null>,
  onFailed: (e: unknown) => void,
): SamplePlayer {
  const audioRef = useRef<HTMLAudioElement | null>(null);
  const audioUrl = useRef<string | null>(null);
  const [noAudio, setNoAudio] = useState<Set<string>>(new Set());
  useEffect(
    () => () => {
      if (audioUrl.current) URL.revokeObjectURL?.(audioUrl.current);
    },
    [],
  );
  const play = async (speaker: string) => {
    try {
      const wav = await fetchSample(speaker);
      if (wav === null) {
        setNoAudio((s) => new Set(s).add(speaker));
        return;
      }
      const bytes = Uint8Array.from(atob(wav), (ch) => ch.charCodeAt(0));
      if (typeof URL.createObjectURL !== "function" || audioRef.current === null) return;
      if (audioUrl.current) URL.revokeObjectURL(audioUrl.current);
      audioUrl.current = URL.createObjectURL(new Blob([bytes], { type: "audio/wav" }));
      audioRef.current.src = audioUrl.current;
      await audioRef.current.play();
    } catch (e) {
      onFailed(e);
    }
  };
  return { audioRef, noAudio, play };
}
