#pragma once
#include <stdbool.h>
#include <stdint.h>
#include <stddef.h>

typedef struct SLHost SLHost;
typedef struct SLHostFiles SLHostFiles;
typedef bool (*sl_host_start_cb)(void *, uint64_t epoch, const char *format_json);
typedef void (*sl_host_stop_cb)(void *, uint64_t epoch);
typedef void (*sl_host_input_cb)(void *, uint64_t epoch, uint32_t kind, int32_t a, int32_t b);
// Clipboard callback returns 0 unavailable, 1 written, 2 read, 3 empty, 4 denied, 5 invalid text.
// On write, *length bytes of UTF-8 are provided in buffer. On read, set *length to bytes written.
// The buffers are only valid during this call.
typedef uint32_t (*sl_host_clipboard_cb)(void *, uint64_t epoch, bool writing, uint8_t *buffer, size_t capacity, size_t *length);

// All callbacks may run off-main. Keep context alive until sl_host_free returns.
SLHost *sl_host_open(const char *config_json, void *context, sl_host_start_cb, sl_host_stop_cb, sl_host_input_cb, char **error);
SLHost *sl_host_open_with_clipboard(const char *config_json, void *context, sl_host_start_cb, sl_host_stop_cb,
                                  sl_host_input_cb, sl_host_clipboard_cb, char **error);
bool sl_host_clipboard_allowed(const SLHost *, uint64_t epoch, bool writing);
// halt and free may block. Never use them from a host callback.
void sl_host_halt(const SLHost *);
void sl_host_free(SLHost *);
void sl_host_string_free(char *);
char *sl_host_status(const SLHost *);
bool sl_host_respond(const SLHost *, uint64_t owner, const char *pin);
bool sl_host_respond_with(const SLHost *, uint64_t owner, const char *pin, bool remember);
bool sl_host_respond_with_chat(const SLHost *, uint64_t owner, const char *pin, bool remember, bool guest_chat);
char *sl_host_local_chat(const SLHost *, const char *request_json);
// Local file work may block. It uses a scoped room, not the capture service lock.
SLHostFiles *sl_host_files(const SLHost *, const char *room_id);
void sl_host_files_free(SLHostFiles *);
char *sl_host_files_status(const SLHostFiles *);
// Offer/approve/cancel return NULL on success or an owned error string.
char *sl_host_files_offer(const SLHostFiles *, const char *selected_path);
char *sl_host_files_approve(const SLHostFiles *, const char *transfer_id, const char *selected_directory, const char *alternate_name);
char *sl_host_files_cancel(const SLHostFiles *, bool incoming, const char *transfer_id);
// NULL policy revokes the device; otherwise the JSON contains its new permissions.
bool sl_host_device_policy(const SLHost *, const char *fingerprint, const char *policy_json);
void sl_host_disconnect_viewer(const SLHost *);
void sl_host_enable_input(const SLHost *, bool enabled);
bool sl_host_video_controls(const SLHost *, uint64_t epoch, uint32_t *bitrate);
void sl_host_force_idr(const SLHost *, uint64_t epoch);
uint32_t sl_host_now_us(void);
void sl_host_video(const SLHost *, uint64_t epoch, const uint8_t *, size_t, bool keyframe, uint32_t capture_us);
void sl_host_pcm(const SLHost *, uint64_t epoch, const float *, size_t sample_count);
