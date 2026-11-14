/* Private config bridge. All inference lives in the pinned external C ABI.
 * Apache-2.0 header provenance: sherpa-onnx commit
 * af2d8d81dbfa61c4cea4c568da78f3982edca005 (v2.0.1).
 */
#include "sherpa-onnx-c-api-2.0.1.h"
#include <string.h>

typedef const SherpaOnnxOfflineTts *(*Create)(const SherpaOnnxOfflineTtsConfig *);
typedef const SherpaOnnxGeneratedAudio *(*Generate)(
    const SherpaOnnxOfflineTts *, const char *, const SherpaOnnxGenerationConfig *,
    SherpaOnnxGeneratedAudioProgressCallbackWithArg, void *);

const SherpaOnnxOfflineTts *wb_supertonic_create(
    Create create, const char *const *paths, int threads) {
  SherpaOnnxOfflineTtsConfig cfg;
  memset(&cfg, 0, sizeof(cfg));
  cfg.model.supertonic.duration_predictor = paths[0];
  cfg.model.supertonic.text_encoder = paths[1];
  cfg.model.supertonic.vector_estimator = paths[2];
  cfg.model.supertonic.vocoder = paths[3];
  cfg.model.supertonic.tts_json = paths[4];
  cfg.model.supertonic.unicode_indexer = paths[5];
  cfg.model.supertonic.voice_style = paths[6];
  cfg.model.num_threads = threads;
  cfg.model.provider = "cpu";
  cfg.max_num_sentences = 1;
  cfg.silence_scale = 1.0f;
  return create(&cfg);
}

const SherpaOnnxGeneratedAudio *wb_supertonic_generate(
    Generate generate, const SherpaOnnxOfflineTts *tts, const char *text,
    const char *extra, int sid, int steps, float speed,
    SherpaOnnxGeneratedAudioProgressCallbackWithArg callback, void *arg) {
  SherpaOnnxGenerationConfig cfg;
  memset(&cfg, 0, sizeof(cfg));
  cfg.silence_scale = 1.0f;
  cfg.speed = speed;
  cfg.sid = sid;
  cfg.num_steps = steps;
  cfg.extra = extra;
  return generate(tts, text, &cfg, callback, arg);
}
