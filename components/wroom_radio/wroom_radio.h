#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    char ssid[33];
    int8_t rssi;
} wroom_ap_entry_t;

typedef struct {
    uint8_t bda[6];
    char bda_str[18];
    char name[65];
    int8_t rssi;
    uint8_t is_audio;
} wroom_bt_entry_t;

int wroom_radio_start(void);
bool wroom_radio_is_ready(void);
bool wroom_radio_wait_transport(int timeout_ms);
void wroom_radio_get_status(char *out_buf, int buf_len);
void wroom_radio_get_ip(char *out_buf, int buf_len);
int wroom_radio_scan(char *out_buf, int buf_len);
int wroom_radio_scan_aps(wroom_ap_entry_t *out_aps, int max_aps);
int wroom_radio_connect(const char *ssid, const char *password);
int wroom_radio_connect_wait(const char *ssid, const char *password, int timeout_ms);
bool wroom_radio_take_saved_creds(char *out_ssid, int ssid_len, char *out_pass, int pass_len);

int sdcard_mount(char *out_info, int buf_len);
int sdcard_unmount(void);
bool sdcard_is_mounted(void);
int sdcard_httpd_start(void);
bool sdcard_web_take_dirty(void);

int audio_play_file(const char *full_path, char *out_msg, int msg_len);
int audio_play_beep(void);
void audio_stop(void);
void audio_request_stop_async(void);
bool audio_is_playing(void);
int audio_set_volume(int vol_0_to_100);
int audio_get_volume(void);

int wroom_bt_ensure_init(void);
bool wroom_bt_is_connected(void);
bool wroom_bt_is_streaming(void);
void wroom_bt_get_status(char *out_buf, int buf_len);
int wroom_bt_scan_devices(wroom_bt_entry_t *out_devs, int max_devs, int duration_1_28s);
int wroom_bt_connect_bda_wait(const uint8_t bda[6], const char *hint_name, int timeout_ms);
int wroom_bt_disconnect_wait(int timeout_ms);
bool wroom_bt_take_saved_device(char *out_bda, int bda_len, char *out_name, int name_len);
size_t wroom_bt_pcm_write(const int16_t *stereo_44k1, size_t frames);
size_t wroom_bt_pcm_free_frames(void);
void wroom_bt_pcm_clear(void);

int audio_sfx_mixer_start(void);
void audio_sfx_mixer_stop(void);
void audio_sfx_submit(const uint8_t *pcm8, uint32_t len, uint32_t rate_hz, uint8_t vol_l, uint8_t vol_r);

typedef bool (*audio_music_render_cb_t)(int16_t *stereo_out, uint32_t frames, void *ctx);
void audio_sfx_set_music_cb(audio_music_render_cb_t cb, void *ctx);

#ifdef __cplusplus
}
#endif
