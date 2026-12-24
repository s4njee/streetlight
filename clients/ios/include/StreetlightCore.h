// C ABI of crates/client-core (src/ffi.rs). Strings returned by sl_* must be freed
// with sl_string_free. Error out-params (char **err) may be NULL.
#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

typedef struct SLClient SLClient;
typedef bool (*sl_configure_cb)(void *ctx, const char *info_json);

// wait_us: how long from now to show the frame, or 0 for as soon as it's decoded (sl_set_smooth).
typedef void (*sl_video_cb)(void *ctx, const uint8_t *data, size_t len, uint32_t frame, bool keyframe, uint64_t wait_us);
typedef void (*sl_audio_cb)(void *ctx, const uint8_t *data, size_t len);

void sl_string_free(char *s);

SLClient *sl_connect(const char *host, const char *client_name, const char *data_dir, const char *caps_json,
                     char **welcome_json, char **err);
SLClient *sl_connect_pinned(const char *host, const char *client_name, const char *data_dir, const char *caps_json,
                            const char *expected, char **welcome_json, char **err);
// retryable is true only for transport timeouts/resets, never a pin mismatch or host rejection.
SLClient *sl_connect_pinned_status(const char *host, const char *client_name, const char *data_dir,
                                   const char *caps_json, const char *expected, char **welcome_json,
                                   char **err, bool *retryable);
void sl_free(SLClient *c);
char *sl_random_pin(void);
int32_t sl_pair(const SLClient *c, const char *pin, char **err);
char *sl_apps_json(const SLClient *c, char **err);
// An app's JPEG or PNG from the host: its length, 0 for none, or -1 with err set.
#define SL_MAX_APP_ARTWORK (768 * 1024)
// The host's running game as JSON ("null" for none); a non-NULL quit quits that app id first.
char *sl_app_session_json(const SLClient *c, const char *quit, char **err);
// This viewer's settings for a game (GAME-12): size [w,h], fps, bitrate_kbps, codec, pads
// ("standard", "buttons", "sticks" or "both"). One left out is as for everything else.
char *sl_game_settings_json(const SLClient *c, const char *app);
bool sl_set_game_settings(const SLClient *c, const char *app, const char *json, char **err);
// Frames evenly spaced rather than as soon as they come (GAME-8).
void sl_set_smooth(const SLClient *c, bool smooth);
// A controller drawn on the screen (GAME-6). A layout is {"controls": [{"control", "x", "y",
// "size"}], "gyro": "off" | "aiming" | "always", "gyro_speed"}, in points from the left and top
// edges or, when negative, the right and bottom ones. Saving {} puts the usual one back.
char *sl_touch_layout_json(const SLClient *c, const char *app);
bool sl_set_touch_layout(const SLClient *c, const char *app, const char *json, char **err);
typedef struct SLTouchPad SLTouchPad;
typedef struct { uint32_t buttons; int16_t lx, ly, rx, ry; uint8_t lt, rt; } SLPadState;
SLTouchPad *sl_touch_new(const char *layout_json);
void sl_touch_free(SLTouchPad *t);
void sl_touch_resize(SLTouchPad *t, float width, float height);
// Where to draw the layout's index-th control: x, y and radius. False past the last.
bool sl_touch_spot(const SLTouchPad *t, size_t index, float *out);
bool sl_touch_hit(const SLTouchPad *t, float x, float y);
// phase: 0 down, 1 move, 2 up. False for a finger that came down on no control.
bool sl_touch_finger(SLTouchPad *t, uint64_t finger, uint8_t phase, float x, float y);
// rad/s about the device's own axes; turns: quarters to the left it's held from upright.
void sl_touch_turned(SLTouchPad *t, float x, float y, float z, uint8_t turns);
void sl_touch_clear(SLTouchPad *t);
SLPadState sl_touch_state(const SLTouchPad *t);
// Not subject to the game's controller layout. Disconnect with sl_input_gamepad_disconnected.
void sl_input_touch_pad(const SLClient *c, uint8_t id, SLPadState state);
intptr_t sl_app_artwork(const SLClient *c, const char *id, uint8_t *out, size_t capacity, char **err);
char *sl_start(const SLClient *c, const char *request_json, sl_video_cb video, sl_audio_cb audio, void *ctx, char **err);
// configure runs synchronously before any media callback. Return false to reject the format.
char *sl_start_configured(const SLClient *c, const char *request_json, sl_configure_cb configure,
                          sl_video_cb video, sl_audio_cb audio, void *ctx, char **err);
// Close without freeing. Can be called while pairing; free only after outstanding calls finish.
void sl_cancel(const SLClient *c);
void sl_disable_input(const SLClient *c);
bool sl_enable_input(const SLClient *c);
/* Input with no picture (DESK-14), to a paired host with extension 17: sl_enable_input then lets
 * input through, sl_stopped_reason says when the host ends it, and sl_stop ends it. */
bool sl_start_input_only(const SLClient *c, char **err);
void sl_stop(const SLClient *c);
char *sl_displays_json(const SLClient *c, char **err);
char *sl_start_display_configured(const SLClient *c, const char *request_json, const char *target_json,
                                  sl_configure_cb configure, sl_video_cb video, sl_audio_cb audio, void *ctx, char **err);
void sl_set_bitrate(const SLClient *c, uint32_t kbps);
// Whether the host can resize the stream's own monitor. sl_resize_display gives it a new size in
// pixels, windows and all: configure runs again on the calling thread before frames at the new
// size, and the stream's epoch changes. Returns StreamInfo JSON, the old size if refused.
bool sl_supports_resize_display(const SLClient *c);
/* A stream of the viewer's own monitors (DESK-7). layout_json is {"monitors": [{"x", "y",
 * "pixel_width", "pixel_height", "scale_120"}]} in the viewer's desktop coordinates; the reply is
 * {"request", "tiles": [{"x", "y", "width", "height"}]}, the request to start with the target
 * {"Match": layout} and where each monitor is in its frame. NULL with err set when it can't be. */
bool sl_supports_display_layout(const SLClient *c);
char *sl_layout_request(const char *layout_json, const char *request_json, char **err);
char *sl_resize_display(const SLClient *c, uint32_t width, uint32_t height, char **err);
/* More than one viewer (DESK-6). A room is JSON: {"viewers": [{"id", "name", "control", "you"}],
 * "asking": [{"id", "name", "control"}], "waiting"}; asks are shown only to the viewer in control.
 * The viewer in control must call sl_follow_viewers for others to ask it. sl_watch asks the viewer
 * in control to let this one watch and blocks until it answers (up to a minute); when the watched
 * stream goes on under new keys, configure runs again on a worker thread and sl_session_epoch and
 * sl_stream_size change. */
bool sl_supports_viewers(const SLClient *c);
/* Saving the stream on this device (DESK-15): Matroska from the next keyframe, the next file
 * "name (2).mkv" when the stream changes size; it stops with the stream. Status JSON is
 * {"seconds", "bytes", "files", "error"}; sl_record_status is NULL when nothing records, and
 * sl_record_stop returns the last. The host shows that this viewer records when
 * sl_supports_recording_notice. */
bool sl_supports_recording_notice(const SLClient *c);

/* What to tell the person here while the PC is locked (DESK-13): that the picture is paused, or that
 * they may type its password. NULL while it is open. */
char *sl_lock_message(const SLClient *c);

/* The privacy screen (DESK-8), for this connection's next streams: 0 off, 1 the host's own
 * monitors go dark, 2 its keyboard and mouse are blocked too. A stream that can't have it fails
 * to start; it needs a monitor of its own (no target, or {"Match": layout}). */
bool sl_supports_privacy_screen(const SLClient *c);
void sl_set_privacy_screen(const SLClient *c, uint8_t mode);
bool sl_record_start(const SLClient *c, const char *path, char **err);
char *sl_record_stop(const SLClient *c);
char *sl_record_status(const SLClient *c);
char *sl_follow_viewers(const SLClient *c, char **err);
char *sl_viewers_json(const SLClient *c);
char *sl_watch(const SLClient *c, const char *request_json, bool full_chroma, sl_configure_cb configure,
               sl_video_cb video, sl_audio_cb audio, void *ctx, char **err);
char *sl_ask_control(const SLClient *c, char **err);
char *sl_answer_viewer(const SLClient *c, uint64_t id, bool allow, char **err);
char *sl_give_control(const SLClient *c, uint64_t id, char **err);
char *sl_ask_to_play(const SLClient *c, char **err);
char *sl_let_play(const SLClient *c, uint64_t id, bool play, char **err);
// Record only while sl_microphone is true. The sound is mono at 48 kHz.
bool sl_supports_microphone(const SLClient *c);
bool sl_set_microphone(const SLClient *c, bool on, char **err);
bool sl_microphone(const SLClient *c);
void sl_push_microphone(const SLClient *c, const float *pcm, size_t count);
void sl_stream_size(const SLClient *c, uint32_t *width, uint32_t *height);
void sl_request_idr(const SLClient *c);
void sl_report_timing(const SLClient *c, uint32_t decode_us, uint32_t present_us);
// Pictures the player has taken in all and those it couldn't decode; 0 taken when it can't tell.
void sl_report_playback(const SLClient *c, uint64_t decoded, uint64_t errors);
// Among the numbers, health: {lines: [text], problem: text or null}, to show as they are.
char *sl_stats_json(const SLClient *c);
// Pairs by a host's link, and returns {address, fingerprint} to connect with. Blocks.
char *sl_accept_invitation(const char *link, const char *client_name, const char *data_dir, char **err);
// The core's part of a support file, as JSON, with nothing private in it.
char *sl_support_json(void);
char *sl_stopped_reason(const SLClient *c);
char *sl_known_hosts_json(const char *data_dir);
void sl_forget_host(const char *data_dir, const char *fingerprint);
bool sl_edit_host(const char *data_dir, const char *fp, const char *name, const char *address);
// Wakes a saved host that sleeps. Blocks for up to some seconds. Null when the packet went out, and
// *through then names the other saved host that sent it, if one did; otherwise the reason.
// Free both with sl_string_free.
char *sl_wake_host(const char *data_dir, const char *fp, const char *client_name, char **through);
// Measures the network to a saved host. Blocks for about four seconds. JSON with kbps, at_least,
// loss_percent, rtt_ms, extra_ms, vpn, address and advice {bitrate_kbps, fec_percent, height, fps,
// text}, or null with *err set. Free both with sl_string_free.
char *sl_test_network(const char *data_dir, const char *fp, const char *client_name, char **err);
char *sl_permissions_json(const SLClient *c);
// On success, a null text value means there was no remote plain text.
bool sl_clipboard_read(const SLClient *c, char **text, char **err);
bool sl_clipboard_write(const SLClient *c, const uint8_t *text, size_t len, char **err);

/* Formatted text and pictures (DESK-3). kind: 0 nothing, 1 plain text, 2 PNG, 3 HTML. data holds
 * len bytes: UTF-8 text, the PNG or UTF-8 HTML; HTML may come with its plain text. Free what
 * sl_clipboard_read_rich filled with sl_clipboard_content_free. Formatted text too large to send
 * goes as its plain text. */
typedef struct {
    uint8_t kind;
    uint8_t *data;
    size_t len;
    char *plain_text;
} SLClipboardContent;
bool sl_supports_rich_clipboard(const SLClient *c);
bool sl_clipboard_read_rich(const SLClient *c, uint64_t epoch, SLClipboardContent *out, char **err);
bool sl_clipboard_write_rich(const SLClient *c, uint64_t epoch, uint8_t kind, const uint8_t *data, size_t len,
                             const char *plain_text, char **err);
void sl_clipboard_content_free(SLClipboardContent *content);
// Snapshot after a successful sl_start and use only for that stream.
uint64_t sl_session_epoch(const SLClient *c);
char *sl_chat_json(const SLClient *c, uint64_t epoch, const char *action_json, char **err);
// File work is synchronous. Return false from progress to request cancellation.
// Stage 0 moves bytes and stage 1 waits for approval. Path arguments stay local.
typedef bool (*sl_file_progress_cb)(void *ctx, uint8_t stage, uint64_t done, uint64_t total);
bool sl_file_copy(const char *source, const char *directory, const char *new_name,
                  sl_file_progress_cb progress, void *ctx, char **err);
char *sl_file_offered_json(const SLClient *c, uint64_t epoch, char **err);
bool sl_file_send(const SLClient *c, uint64_t epoch, const char *source,
                  sl_file_progress_cb progress, void *ctx, char **err);
bool sl_file_receive(const SLClient *c, uint64_t epoch, const char *offer_json, const char *directory,
                     sl_file_progress_cb progress, void *ctx, char **err);

/* A transfer that outlives its connection (DESK-4). sl_file_job_run blocks: 0 finished, 1 failed or
 * cancelled (err says why), 2 the connection dropped: run it again on the next stream with the
 * same host to carry on from its last chunk. Stop a running job by returning false from its progress
 * callback; sl_file_job_cancel ends one that isn't running, such as an interrupted one. */
typedef struct SLFileJob SLFileJob;
SLFileJob *sl_file_job_send(const char *source, char **err);
SLFileJob *sl_file_job_receive(const char *offer_json, const char *directory, char **err);
char *sl_file_job_name(const SLFileJob *job);
uint64_t sl_file_job_total(const SLFileJob *job);
uint8_t sl_file_job_run(const SLFileJob *job, const SLClient *c, uint64_t epoch,
                        sl_file_progress_cb progress, void *ctx, char **err);
void sl_file_job_cancel(const SLFileJob *job, const SLClient *c, uint64_t epoch);
void sl_file_job_free(SLFileJob *job);
bool sl_reconnectable(const SLClient *c);
char *sl_discover_json(uint32_t timeout_ms);

void sl_input_key(const SLClient *c, uint16_t evdev_code, bool down);
bool sl_supports_pen(const SLClient *c);
void sl_input_pen(const SLClient *c, uint16_t x, uint16_t y, uint16_t pressure, int8_t tilt_x, int8_t tilt_y, uint8_t flags);
bool sl_supports_text(const SLClient *c);
void sl_input_text(const SLClient *c, const char *old_text, const char *new_text);
void sl_input_mouse_move(const SLClient *c, int32_t dx, int32_t dy);
void sl_input_mouse_abs(const SLClient *c, uint16_t x, uint16_t y);
void sl_input_mouse_button(const SLClient *c, uint8_t button, bool down);
void sl_input_scroll(const SLClient *c, int32_t dx, int32_t dy);
void sl_input_touch(const SLClient *c, uint8_t id, uint8_t phase, uint16_t x, uint16_t y);
void sl_input_gamepad(const SLClient *c, uint8_t id, uint32_t buttons, int16_t lx, int16_t ly, int16_t rx, int16_t ry,
                      uint8_t lt, uint8_t rt);
void sl_input_gamepad_disconnected(const SLClient *c, uint8_t id);

// What one controller's motors should do now, replacing its last command. low and high are the
// strong and weak motors, 0-65535. Both zero means stop.
typedef struct { uint8_t id; uint16_t low, high, duration_ms; } SLRumble;
// Writes the commands received since the last call (up to 4) and returns how many. Poll while
// controllers are in use: unread commands expire after 100 ms.
size_t sl_take_rumble(const SLClient *c, SLRumble *out, size_t capacity);

// The host's pointer, for viewers that draw it themselves ("cursor_metadata": true in their caps,
// and in the stream's info when the host agreed). Positions are in pixels of a source_width x
// source_height picture, top-left origin. Draw image shape_id (sl_pointer_image) with its hotspot
// at x, y while visible. captured: an app on the host took the mouse, as games do; lock the
// viewer's pointer and send sl_input_mouse_move until it turns false. Ask on every frame.
typedef struct { int32_t x, y; uint32_t source_width, source_height, shape_id; bool visible, captured; } SLPointer;
bool sl_pointer(const SLClient *c, SLPointer *out);
// Premultiplied RGBA8, width * 4 bytes a row, at most 256 x 256. Returns the bytes written, or 0
// when shape_id is no longer the host's image or capacity is short.
size_t sl_pointer_image(const SLClient *c, uint32_t shape_id, uint32_t *width, uint32_t *height,
                        int32_t *hotspot_x, int32_t *hotspot_y, uint8_t *rgba, size_t capacity);

// The host's sound (GAME-9). Ask for sl_audio_channels_for_speakers(output channels) in the caps'
// audio_channels: 2, 6 (5.1) or 8 (7.1); the stream's info says what the host sends. Decode each
// packet with a decoder for that many channels: interleaved 48 kHz floats in WAVE order
// (FL FR FC LFE RL RR SL SR), the frames returned, or -1. len 0 conceals a lost packet. capacity
// counts floats; 5760 * channels always fits.
typedef struct SLAudioDecoder SLAudioDecoder;
uint8_t sl_audio_channels_for_speakers(uint32_t speakers);
SLAudioDecoder *sl_audio_decoder_new(uint8_t channels);
int32_t sl_audio_decode(SLAudioDecoder *d, const uint8_t *packet, size_t len, float *pcm, size_t capacity);
void sl_audio_decoder_free(SLAudioDecoder *d);

// DualSense support (host extension 22). When true, send sl_input_pad_state instead of
// sl_input_gamepad, with kind 0 Xbox, 1 DualSense, 2 DualSense Edge, and for a DualSense its
// motion, touchpad and battery. Motion is gyro in rad/s and acceleration in m/s² in SDL's axes
// (x right, y up, z toward the player), stamped in microseconds. Touchpad positions are 0-65535.
bool sl_presents_dualsense(const SLClient *c);
void sl_input_pad_state(const SLClient *c, uint8_t kind, uint8_t id, uint32_t buttons, int16_t lx, int16_t ly,
                        int16_t rx, int16_t ry, uint8_t lt, uint8_t rt);
void sl_input_pad_motion(const SLClient *c, uint8_t id, uint32_t timestamp_us, float gx, float gy, float gz,
                         float ax, float ay, float az);
void sl_input_pad_touchpad(const SLClient *c, uint8_t id, bool down0, uint16_t x0, uint16_t y0,
                           bool down1, uint16_t x1, uint16_t y1);
void sl_input_pad_battery(const SLClient *c, uint8_t id, uint8_t percent, bool charging);
// The light bar colour and player lights (five bits, lowest leftmost) a game set on a controller.
typedef struct { uint8_t id, r, g, b, player; } SLLight;
// Writes the light bars changed since the last call (up to 4) and returns how many.
size_t sl_take_lights(const SLClient *c, SLLight *out, size_t capacity);
