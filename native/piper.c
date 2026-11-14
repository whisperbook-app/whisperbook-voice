/* Private Piper bridge against sherpa-onnx v1.13.8, commit
 * 11afbd009a7f8c08f4bcf2fc1b265d0df4670fbf. Its legacy runtime includes
 * the separately noticed eSpeak phonemizer. Never pass 2.0.1 structs here. */
#include "sherpa-onnx-c-api-1.13.8.h"
#include <string.h>
typedef const SherpaOnnxOfflineTts *(*Create)(const SherpaOnnxOfflineTtsConfig *);
typedef const SherpaOnnxGeneratedAudio *(*Generate)(
    const SherpaOnnxOfflineTts *, const char *, const SherpaOnnxGenerationConfig *,
    SherpaOnnxGeneratedAudioProgressCallbackWithArg, void *);
const SherpaOnnxOfflineTts *wb_piper_create(Create create, const char *model,
    const char *tokens, const char *data, int threads) {
  SherpaOnnxOfflineTtsConfig cfg;
  memset(&cfg, 0, sizeof(cfg));
  cfg.model.vits.model = model;
  cfg.model.vits.tokens = tokens;
  cfg.model.vits.data_dir = data;
  cfg.model.vits.noise_scale = 0.667f;
  cfg.model.vits.noise_scale_w = 0.8f;
  cfg.model.vits.length_scale = 1.0f;
  cfg.model.num_threads = threads;
  cfg.model.provider = "cpu";
  cfg.max_num_sentences = 1;
  cfg.silence_scale = 1.0f;
  return create(&cfg);
}
const SherpaOnnxGeneratedAudio *wb_piper_generate(Generate generate,
    const SherpaOnnxOfflineTts *tts, const char *text, int sid, float speed,
    SherpaOnnxGeneratedAudioProgressCallbackWithArg callback, void *arg) {
  SherpaOnnxGenerationConfig cfg;
  memset(&cfg, 0, sizeof(cfg));
  cfg.sid = sid;
  cfg.speed = speed;
  cfg.silence_scale = 1.0f;
  return generate(tts, text, &cfg, callback, arg);
}
