#ifndef WHISPERBOOK_VOICE_H
#define WHISPERBOOK_VOICE_H

#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Live event callback invoked once per Contracts v2.0 JSON event line. */
typedef void (*wb_voice_event_cb)(const char *event_json, void *user_data);

/* Cooperative cancellation callback; returning true requests cancellation. */
typedef bool (*wb_voice_cancel_cb)(void *user_data);

/* Return canonical Contracts v2.0 capabilities JSON. Free with wb_voice_free. */
char *wb_voice_describe(void);

/* Execute one Contracts v2.0 invocation synchronously.
 * Returns a JSON array of emitted events (always ending with a terminal event).
 * Free the returned string exactly once with wb_voice_free. */
char *wb_voice_call(const char *invocation_json, const char *store_path);

/* Execute one Contracts v2.0 invocation with live event streaming and cancellation.
 * Both callbacks may be NULL. Returns the complete JSON array of emitted events.
 * Free the returned string exactly once with wb_voice_free. */
char *wb_voice_call_with_events(
    const char *invocation_json,
    const char *store_path,
    wb_voice_event_cb event_cb,
    wb_voice_cancel_cb cancel_cb,
    void *user_data);

/* Release a string previously returned by wb_voice_describe/call/call_with_events. */
void wb_voice_free(char *ptr);

/* Drop process-local warm neural models after current synchronous calls end. */
void wb_voice_release_models(void);

#ifdef __cplusplus
}
#endif

#endif
