/**
 * Pure 16 kHz mono PCM16 WAV encoding & resampling helpers for Anvil Voice dictation.
 * Matches the wire format expected by `POST /api/v1/voice/transcribe`.
 */

export const WAV_SAMPLE_RATE = 16_000;
export const MAX_AUDIO_BYTES = 4 * 1024 * 1024;
export const MAX_RECORDING_MS = 90_000;
export const LIVE_PREVIEW_INTERVAL_MS = 1_200;

export function concatFloat32(chunks: readonly Float32Array[]): Float32Array {
  let total = 0;
  for (const chunk of chunks) {
    total += chunk.length;
  }
  const merged = new Float32Array(total);
  let offset = 0;
  for (const chunk of chunks) {
    merged.set(chunk, offset);
    offset += chunk.length;
  }
  return merged;
}

export function downsampleTo16k(
  samples: Float32Array,
  inputRate: number,
  targetRate: number = WAV_SAMPLE_RATE,
): Float32Array {
  if (!Number.isFinite(inputRate) || inputRate <= 0 || inputRate === targetRate) {
    return samples;
  }
  const ratio = inputRate / targetRate;
  const outputLength = Math.max(1, Math.floor(samples.length / ratio));
  const out = new Float32Array(outputLength);
  let offsetResult = 0;
  let offsetBuffer = 0;
  while (offsetResult < outputLength) {
    const nextOffsetBuffer = Math.min(
      samples.length,
      Math.round((offsetResult + 1) * ratio),
    );
    let accum = 0;
    let count = 0;
    for (let i = offsetBuffer; i < nextOffsetBuffer; i += 1) {
      accum += samples[i] ?? 0;
      count += 1;
    }
    out[offsetResult] = count > 0 ? accum / count : 0;
    offsetResult += 1;
    offsetBuffer = nextOffsetBuffer;
  }
  return out;
}

export function hasVoiceEnergy(samples: Float32Array): boolean {
  if (samples.length < 400) {
    return false;
  }
  let sumSq = 0;
  for (let i = 0; i < samples.length; i += 1) {
    const v = samples[i] ?? 0;
    sumSq += v * v;
  }
  const rms = Math.sqrt(sumSq / samples.length);
  return rms >= 0.0025;
}

export function encodePcm16Wav(
  samples: Float32Array,
  sampleRate: number = WAV_SAMPLE_RATE,
): Uint8Array {
  const numSamples = samples.length;
  const dataBytes = numSamples * 2;
  const buffer = new ArrayBuffer(44 + dataBytes);
  const view = new DataView(buffer);

  writeAscii(view, 0, "RIFF");
  view.setUint32(4, 36 + dataBytes, true);
  writeAscii(view, 8, "WAVE");
  writeAscii(view, 12, "fmt ");
  view.setUint32(16, 16, true); // PCM chunk size
  view.setUint16(20, 1, true); // PCM format
  view.setUint16(22, 1, true); // mono
  view.setUint32(24, sampleRate, true);
  view.setUint32(28, sampleRate * 2, true); // byte rate
  view.setUint16(32, 2, true); // block align
  view.setUint16(34, 16, true); // bits per sample
  writeAscii(view, 36, "data");
  view.setUint32(40, dataBytes, true);

  let offset = 44;
  for (let i = 0; i < numSamples; i += 1) {
    const clamped = Math.max(-1, Math.min(1, samples[i] ?? 0));
    view.setInt16(offset, clamped < 0 ? clamped * 0x8000 : clamped * 0x7fff, true);
    offset += 2;
  }

  return new Uint8Array(buffer);
}

function writeAscii(view: DataView, offset: number, text: string): void {
  for (let i = 0; i < text.length; i += 1) {
    view.setUint8(offset + i, text.charCodeAt(i));
  }
}
