// Decode the WebView's native recording format on-device. An OfflineAudioContext
// resamples on decode; Whisper consumes mono, signed 16-bit little-endian PCM.
export async function localWav(recording: ArrayBuffer): Promise<Uint8Array> {
  const audio = await new OfflineAudioContext(1, 1, 16000).decodeAudioData(recording);
  const channels = Array.from({ length: audio.numberOfChannels }, (_, i) => audio.getChannelData(i));
  const bytes = new Uint8Array(44 + audio.length * 2);
  const view = new DataView(bytes.buffer);
  const tag = (offset: number, text: string) => bytes.set(new TextEncoder().encode(text), offset);
  tag(0, 'RIFF');
  view.setUint32(4, bytes.length - 8, true);
  tag(8, 'WAVEfmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, audio.sampleRate, true);
  view.setUint32(28, audio.sampleRate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  tag(36, 'data');
  view.setUint32(40, bytes.length - 44, true);
  for (let i = 0; i < audio.length; i++) {
    let sum = 0;
    for (const channel of channels) sum += channel[i];
    view.setInt16(44 + i * 2, Math.min(32767, Math.max(-32768, sum / channels.length * 32768)), true);
  }
  return bytes;
}
