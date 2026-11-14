#ifndef WHISPERBOOK_VOICE_H
#define WHISPERBOOK_VOICE_H
#ifdef __cplusplus
extern "C" {
#endif
/* UTF-8 NUL-terminated arguments; returned owned NDJSON must be released once.
 * Calls are synchronous. The Rust API additionally exposes cancellation/limits.
 * Host selects the store; portable invocation never contains a filesystem path.
 * Capabilities: an invocation_json that is a JSON object with "action":"describe"
 * (other fields ignored; store_path unused and may be NULL) returns the describe()
 * capability document as one line of JSON instead of events. */
char *wb_voice_call(const char *store_path, const char *invocation_json);
void wb_voice_free(char *events);
/* Drop the process-local warm neural model after current synchronous calls end. */
void wb_voice_release_models(void);
#ifdef __cplusplus
}
#endif
#endif
