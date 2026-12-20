export const COHERE_MODEL_ID = "cohere-transcribe-2.0";
export const COHERE_NANO_MODEL_ID = "cohere-transcribe-2.0-nano";
export const isCohereModel = (id: string) =>
  id === COHERE_MODEL_ID || id === COHERE_NANO_MODEL_ID;

export const GROQ_MODEL_ID = "groq-whisper-large-v3";

export const SCRIBE_LIVE_MODEL_ID = "elevenlabs-scribe-v3-live";

export const SONIOX_LIVE_MODEL_ID = "soniox-stt-rt-v6";

export const isLiveDictationModel = (modelId: string): boolean =>
  modelId === SCRIBE_LIVE_MODEL_ID || modelId === SONIOX_LIVE_MODEL_ID;

export const isCloudModel = (modelId: string): boolean =>
  modelId.startsWith("groq-") ||
  modelId.startsWith("openai-") ||
  isLiveDictationModel(modelId);
