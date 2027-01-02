import { useEffect } from "react";

import type { Question } from "./types";

export const canSpeak = () => typeof window !== "undefined" && "speechSynthesis" in window;

/** Reads each question aloud once, and stops on replacement, recording and unmount. */
export function useSpeech(question: Question | null, locale: string, quiet: boolean) {
  const id = question?.question_id;
  const kind = question?.kind;
  const text = question?.text;
  // biome-ignore lint/correctness/useExhaustiveDependencies: a follow-up shares its question's id, so `id` and `kind` mark a new one.
  useEffect(() => {
    if (!text || !canSpeak()) return;
    const utterance = new SpeechSynthesisUtterance(text);
    utterance.lang = locale;
    window.speechSynthesis.speak(utterance);
    return () => window.speechSynthesis.cancel();
  }, [id, kind, text, locale]);

  useEffect(() => {
    if (quiet && canSpeak()) window.speechSynthesis.cancel();
  }, [quiet]);
}
