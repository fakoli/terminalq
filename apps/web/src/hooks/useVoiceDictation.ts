import { useCallback, useEffect, useRef, useState } from "react";

import { fetchVoiceStatus, transcribeVoiceWav } from "../api/voiceClient";
import {
  LIVE_PREVIEW_INTERVAL_MS,
  MAX_AUDIO_BYTES,
  MAX_RECORDING_MS,
  WAV_SAMPLE_RATE,
  concatFloat32,
  downsampleTo16k,
  encodePcm16Wav,
  hasVoiceEnergy,
} from "../api/voiceWav";

export type VoiceDictationState = "idle" | "recording" | "tidying";

export interface UseVoiceDictationOptions {
  readonly disabled?: boolean;
  readonly statusCheckEnabled?: boolean;
  readonly baseUrl?: string;
  readonly getDraft: () => string;
  readonly getSelection: () => { readonly start: number; readonly end: number } | null;
  readonly onApplyDraft: (nextDraft: string, cursorPos: number) => void;
}

export interface VoiceDictationController {
  readonly status: VoiceDictationState;
  readonly configured: boolean | null;
  readonly liveTranscript: string;
  readonly elapsedSeconds: number;
  readonly notice: string | null;
  readonly error: string | null;
  readonly toggleRecording: () => void;
  readonly stopRecording: () => void;
  readonly cancelRecording: () => void;
  readonly dismissFeedback: () => void;
}

interface DictationSpan {
  readonly prefix: string;
  readonly suffix: string;
}

function spliceDictationText(span: DictationSpan, spoken: string): {
  readonly body: string;
  readonly cursor: number;
} {
  const trimmed = spoken.trim();
  if (!trimmed) {
    return { body: span.prefix + span.suffix, cursor: span.prefix.length };
  }
  const needsLeadSpace = span.prefix.length > 0 && !/\s$/.test(span.prefix);
  const needsTrailSpace = span.suffix.length > 0 && !/^\s/.test(span.suffix);
  const lead = needsLeadSpace ? " " : "";
  const trail = needsTrailSpace ? " " : "";
  const nextBody = span.prefix + lead + trimmed + trail + span.suffix;
  const cursor = span.prefix.length + lead.length + trimmed.length;
  return { body: nextBody, cursor };
}

export function useVoiceDictation({
  disabled = false,
  statusCheckEnabled = true,
  baseUrl,
  getDraft,
  getSelection,
  onApplyDraft,
}: UseVoiceDictationOptions): VoiceDictationController {
  const [status, setStatus] = useState<VoiceDictationState>("idle");
  const [configured, setConfigured] = useState<boolean | null>(null);
  const [liveTranscript, setLiveTranscript] = useState("");
  const [elapsedSeconds, setElapsedSeconds] = useState(0);
  const [notice, setNotice] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const mountedRef = useRef(true);
  const statusRef = useRef<VoiceDictationState>("idle");
  statusRef.current = status;

  const streamRef = useRef<MediaStream | null>(null);
  const audioCtxRef = useRef<AudioContext | null>(null);
  const processorRef = useRef<ScriptProcessorNode | null>(null);
  const sourceRef = useRef<MediaStreamAudioSourceNode | null>(null);
  const chunksRef = useRef<Float32Array[]>([]);
  const sampleRateRef = useRef<number>(48_000);
  const spanRef = useRef<DictationSpan | null>(null);
  const startedAtRef = useRef<number>(0);
  const previewTimerRef = useRef<number | null>(null);
  const elapsedTimerRef = useRef<number | null>(null);
  const maxDurationTimerRef = useRef<number | null>(null);
  const noticeTimerRef = useRef<number | null>(null);
  const startingRef = useRef(false);
  const previewInFlightRef = useRef(false);
  const previewAbortRef = useRef<AbortController | null>(null);
  const finalAbortRef = useRef<AbortController | null>(null);

  const getDraftRef = useRef(getDraft);
  getDraftRef.current = getDraft;
  const getSelectionRef = useRef(getSelection);
  getSelectionRef.current = getSelection;
  const onApplyDraftRef = useRef(onApplyDraft);
  onApplyDraftRef.current = onApplyDraft;

  useEffect(() => {
    mountedRef.current = true;
    const ac = new AbortController();
    if (statusCheckEnabled) {
      fetchVoiceStatus({ baseUrl }, ac.signal)
        .then((res) => {
          if (mountedRef.current) {
            setConfigured(res.configured);
          }
        })
        .catch(() => {
          if (mountedRef.current) {
            setConfigured(false);
          }
        });
    }
    return () => {
      mountedRef.current = false;
      ac.abort();
      previewAbortRef.current?.abort();
      finalAbortRef.current?.abort();
      if (previewTimerRef.current !== null) window.clearInterval(previewTimerRef.current);
      if (elapsedTimerRef.current !== null) window.clearInterval(elapsedTimerRef.current);
      if (maxDurationTimerRef.current !== null) window.clearTimeout(maxDurationTimerRef.current);
      if (noticeTimerRef.current !== null) window.clearTimeout(noticeTimerRef.current);
      try {
        processorRef.current?.disconnect();
        sourceRef.current?.disconnect();
        void audioCtxRef.current?.close();
        streamRef.current?.getTracks().forEach((track) => track.stop());
      } catch {
        // Ignore teardown errors on unmount.
      }
    };
  }, [baseUrl, statusCheckEnabled]);

  const cleanupAudioGraph = useCallback(() => {
    if (previewTimerRef.current !== null) {
      window.clearInterval(previewTimerRef.current);
      previewTimerRef.current = null;
    }
    if (elapsedTimerRef.current !== null) {
      window.clearInterval(elapsedTimerRef.current);
      elapsedTimerRef.current = null;
    }
    if (maxDurationTimerRef.current !== null) {
      window.clearTimeout(maxDurationTimerRef.current);
      maxDurationTimerRef.current = null;
    }
    previewAbortRef.current?.abort();
    previewAbortRef.current = null;
    previewInFlightRef.current = false;

    try {
      processorRef.current?.disconnect();
    } catch {
      // ignore
    }
    try {
      sourceRef.current?.disconnect();
    } catch {
      // ignore
    }
    processorRef.current = null;
    sourceRef.current = null;

    if (audioCtxRef.current) {
      void audioCtxRef.current.close().catch(() => {});
      audioCtxRef.current = null;
    }
    if (streamRef.current) {
      streamRef.current.getTracks().forEach((track) => track.stop());
      streamRef.current = null;
    }
    startingRef.current = false;
  }, []);

  const cancelRecording = useCallback(() => {
    finalAbortRef.current?.abort();
    finalAbortRef.current = null;
    cleanupAudioGraph();
    chunksRef.current = [];
    spanRef.current = null;
    setStatus("idle");
    setLiveTranscript("");
    setElapsedSeconds(0);
    setError(null);
    setNotice(null);
  }, [cleanupAudioGraph]);

  const flashNotice = useCallback((message: string) => {
    if (!mountedRef.current) return;
    setNotice(message);
    if (noticeTimerRef.current !== null) {
      window.clearTimeout(noticeTimerRef.current);
    }
    noticeTimerRef.current = window.setTimeout(() => {
      if (mountedRef.current) {
        setNotice(null);
      }
    }, 3_500);
  }, []);

  const encodeCurrentAudio = useCallback((): Uint8Array | null => {
    const merged = concatFloat32(chunksRef.current);
    if (merged.length === 0) {
      return null;
    }
    const downsampled = downsampleTo16k(merged, sampleRateRef.current, WAV_SAMPLE_RATE);
    if (!hasVoiceEnergy(downsampled)) {
      return null;
    }
    const wav = encodePcm16Wav(downsampled, WAV_SAMPLE_RATE);
    if (wav.byteLength > MAX_AUDIO_BYTES) {
      const maxSamples = Math.floor((MAX_AUDIO_BYTES - 44) / 2);
      return encodePcm16Wav(downsampled.subarray(0, maxSamples), WAV_SAMPLE_RATE);
    }
    return wav;
  }, []);

  const stopRecording = useCallback(() => {
    if (statusRef.current !== "recording") {
      return;
    }
    const span = spanRef.current;
    const wav = encodeCurrentAudio();
    cleanupAudioGraph();
    chunksRef.current = [];

    if (!wav || !span) {
      setStatus("idle");
      setLiveTranscript("");
      setElapsedSeconds(0);
      setError("No speech detected. Check your microphone and try again.");
      return;
    }

    setStatus("tidying");
    setError(null);
    const ac = new AbortController();
    finalAbortRef.current = ac;

    transcribeVoiceWav(wav, { cleanup: true }, { baseUrl }, ac.signal)
      .then((res) => {
        if (!mountedRef.current) return;
        const finalText = res.text.trim();
        if (finalText) {
          const next = spliceDictationText(span, finalText);
          onApplyDraftRef.current(next.body, next.cursor);
          setLiveTranscript(finalText);
          flashNotice(
            res.cleaned ? "Tidied with Anvil Voice" : "Transcribed with Anvil Voice",
          );
        } else {
          setError("No words were transcribed from the recording.");
        }
      })
      .catch((err: unknown) => {
        if (!mountedRef.current || ac.signal.aborted) return;
        const msg =
          err instanceof Error && err.message
            ? err.message
            : "Anvil Voice transcription failed.";
        setError(msg);
      })
      .finally(() => {
        if (mountedRef.current && finalAbortRef.current === ac) {
          setStatus("idle");
          setElapsedSeconds(0);
          spanRef.current = null;
          finalAbortRef.current = null;
        }
      });
  }, [baseUrl, cleanupAudioGraph, encodeCurrentAudio, flashNotice]);

  const startRecording = useCallback(async () => {
    if (disabled || startingRef.current || statusRef.current !== "idle") {
      return;
    }
    startingRef.current = true;
    setError(null);
    setNotice(null);

    if (configured === false) {
      startingRef.current = false;
      setError("Anvil Voice is unavailable in synthetic mode or not configured on this host.");
      return;
    }
    if (
      typeof navigator === "undefined" ||
      !navigator.mediaDevices ||
      typeof navigator.mediaDevices.getUserMedia !== "function"
    ) {
      startingRef.current = false;
      setError("Microphone recording is not available in this browser context (HTTPS required).");
      return;
    }

    const currentDraft = getDraftRef.current();
    const sel = getSelectionRef.current();
    const start = sel ? sel.start : currentDraft.length;
    const end = sel ? sel.end : currentDraft.length;
    spanRef.current = {
      prefix: currentDraft.slice(0, start),
      suffix: currentDraft.slice(end),
    };

    try {
      const stream = await navigator.mediaDevices.getUserMedia({ audio: true });
      if (!mountedRef.current || !startingRef.current) {
        stream.getTracks().forEach((track) => track.stop());
        return;
      }
      const AudioCtxCtor =
        window.AudioContext ||
        (window as unknown as { webkitAudioContext?: typeof AudioContext }).webkitAudioContext;
      if (!AudioCtxCtor) {
        startingRef.current = false;
        stream.getTracks().forEach((track) => track.stop());
        setError("Web Audio API is unavailable in this browser.");
        return;
      }

      const audioCtx = new AudioCtxCtor();
      if (audioCtx.state === "suspended") {
        await audioCtx.resume();
      }
      if (!mountedRef.current || !startingRef.current) {
        void audioCtx.close().catch(() => {});
        stream.getTracks().forEach((track) => track.stop());
        return;
      }
      startingRef.current = false;
      const source = audioCtx.createMediaStreamSource(stream);
      const processor = audioCtx.createScriptProcessor(4096, 1, 1);

      chunksRef.current = [];
      sampleRateRef.current = audioCtx.sampleRate || 48_000;
      processor.onaudioprocess = (event: AudioProcessingEvent) => {
        const channel = event.inputBuffer.getChannelData(0);
        if (channel && channel.length > 0) {
          chunksRef.current.push(new Float32Array(channel));
        }
      };

      source.connect(processor);
      processor.connect(audioCtx.destination);

      streamRef.current = stream;
      audioCtxRef.current = audioCtx;
      sourceRef.current = source;
      processorRef.current = processor;
      startedAtRef.current = Date.now();

      setStatus("recording");
      setLiveTranscript("");
      setElapsedSeconds(0);

      elapsedTimerRef.current = window.setInterval(() => {
        if (!mountedRef.current || statusRef.current !== "recording") return;
        setElapsedSeconds(Math.floor((Date.now() - startedAtRef.current) / 1000));
      }, 250);

      previewTimerRef.current = window.setInterval(() => {
        if (
          !mountedRef.current ||
          statusRef.current !== "recording" ||
          previewInFlightRef.current
        ) {
          return;
        }
        const wav = encodeCurrentAudio();
        const span = spanRef.current;
        if (!wav || !span) {
          return;
        }
        previewInFlightRef.current = true;
        const ac = new AbortController();
        previewAbortRef.current = ac;
        transcribeVoiceWav(wav, { preview: true }, { baseUrl }, ac.signal)
          .then((res) => {
            if (!mountedRef.current || statusRef.current !== "recording") return;
            const previewText = res.text.trim();
            if (previewText) {
              setLiveTranscript(previewText);
              const next = spliceDictationText(span, previewText);
              onApplyDraftRef.current(next.body, next.cursor);
            }
          })
          .catch(() => {
            // Live preview errors are non-fatal; final pass will still run on stop.
          })
          .finally(() => {
            previewInFlightRef.current = false;
            if (previewAbortRef.current === ac) {
              previewAbortRef.current = null;
            }
          });
      }, LIVE_PREVIEW_INTERVAL_MS);

      maxDurationTimerRef.current = window.setTimeout(() => {
        if (mountedRef.current && statusRef.current === "recording") {
          stopRecording();
        }
      }, MAX_RECORDING_MS);
    } catch (err: unknown) {
      cleanupAudioGraph();
      const msg =
        err instanceof Error && err.name === "NotAllowedError"
          ? "Microphone permission was denied. Allow mic access in your browser to dictate."
          : err instanceof Error && err.message
            ? err.message
            : "Could not start microphone recording.";
      setError(msg);
      setStatus("idle");
      spanRef.current = null;
    }
  }, [baseUrl, cleanupAudioGraph, configured, disabled, encodeCurrentAudio, stopRecording]);

  const toggleRecording = useCallback(() => {
    if (statusRef.current === "recording") {
      stopRecording();
    } else if (statusRef.current === "idle") {
      void startRecording();
    }
  }, [startRecording, stopRecording]);

  const dismissFeedback = useCallback(() => {
    setError(null);
    setNotice(null);
  }, []);

  return {
    status,
    configured,
    liveTranscript,
    elapsedSeconds,
    notice,
    error,
    toggleRecording,
    stopRecording,
    cancelRecording,
    dismissFeedback,
  };
}
