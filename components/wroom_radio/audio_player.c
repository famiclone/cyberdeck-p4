#include "wroom_radio.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <math.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "freertos/semphr.h"
#include "esp_log.h"
#include "driver/gpio.h"
#include "driver/i2c.h"
#include "driver/i2s_std.h"
#include "es8311.h"

#pragma GCC diagnostic push
#pragma GCC diagnostic ignored "-Wall"
#pragma GCC diagnostic ignored "-Wextra"
#pragma GCC diagnostic ignored "-Wunused-parameter"
#pragma GCC diagnostic ignored "-Wsign-compare"
#define MINIMP3_NO_SIMD
#define MINIMP3_IMPLEMENTATION
#include "minimp3.h"
#pragma GCC diagnostic pop

static const char *TAG = "AUDIO_P4";

// Апаратна розпіновка аудіо Waveshare ESP32-P4-Pico (ES8311 + NS4150B)
#define PIN_I2C_SDA   7
#define PIN_I2C_SCL   8
#define I2C_PORT_NUM  I2C_NUM_0

#define PIN_I2S_MCLK  13
#define PIN_I2S_BCLK  12
#define PIN_I2S_WS    10
#define PIN_I2S_DOUT  9
#define PIN_I2S_DIN   11
#define PIN_PA_CTRL   53

static bool s_hw_ready = false;
static bool s_pa_on = false;
static i2s_chan_handle_t s_tx_chan = NULL;
static es8311_handle_t s_es8311 = NULL;
static uint32_t s_cur_rate = 0;
static int s_volume = 75;
static volatile bool s_playing = false;
static volatile bool s_stop_req = false;
static char s_play_path[256];

static uint32_t s_rs_rate = 0;
static uint32_t s_rs_pos_fp = 0;
static int32_t s_rs_prev_l = 0;
static int32_t s_rs_prev_r = 0;
static bool s_rs_has_prev = false;

static void audio_resampler_reset(void) {
    s_rs_rate = 0;
    s_rs_pos_fp = 0;
    s_rs_prev_l = 0;
    s_rs_prev_r = 0;
    s_rs_has_prev = false;
}

static void pa_enable(bool en) {
    if (s_hw_ready) {
        gpio_set_level(PIN_PA_CTRL, en ? 1 : 0);
    }
    s_pa_on = en && s_hw_ready;
}

static esp_err_t audio_hw_init(uint32_t sample_rate) {
    if (sample_rate < 8000) sample_rate = 8000;
    if (sample_rate > 48000) sample_rate = 48000;

    if (!s_hw_ready) {
        gpio_config_t pa_conf = {
            .pin_bit_mask = (1ULL << PIN_PA_CTRL),
            .mode = GPIO_MODE_OUTPUT,
            .pull_up_en = GPIO_PULLUP_DISABLE,
            .pull_down_en = GPIO_PULLDOWN_DISABLE,
            .intr_type = GPIO_INTR_DISABLE,
        };
        gpio_config(&pa_conf);
        gpio_set_level(PIN_PA_CTRL, 0);
        s_pa_on = false;

        i2c_config_t i2c_cfg = {
            .mode = I2C_MODE_MASTER,
            .sda_io_num = PIN_I2C_SDA,
            .scl_io_num = PIN_I2C_SCL,
            .sda_pullup_en = GPIO_PULLUP_ENABLE,
            .scl_pullup_en = GPIO_PULLUP_ENABLE,
            .master.clk_speed = 100000,
        };
        esp_err_t err = i2c_param_config(I2C_PORT_NUM, &i2c_cfg);
        if (err == ESP_OK) {
            err = i2c_driver_install(I2C_PORT_NUM, I2C_MODE_MASTER, 0, 0, 0);
            if (err == ESP_ERR_INVALID_STATE || err == ESP_FAIL) {
                err = ESP_OK; // Вже встановлено
            }
        }
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "I2C init failed: 0x%x", (unsigned)err);
            return err;
        }

        i2s_chan_config_t chan_cfg = I2S_CHANNEL_DEFAULT_CONFIG(I2S_NUM_0, I2S_ROLE_MASTER);
        chan_cfg.auto_clear = true;
        chan_cfg.dma_desc_num = 6;
        chan_cfg.dma_frame_num = 256;
        err = i2s_new_channel(&chan_cfg, &s_tx_chan, NULL);
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "i2s_new_channel failed: 0x%x", (unsigned)err);
            return err;
        }

        i2s_std_config_t std_cfg = {
            .clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(sample_rate),
            .slot_cfg = I2S_STD_PHILIPS_SLOT_DEFAULT_CONFIG(I2S_DATA_BIT_WIDTH_16BIT, I2S_SLOT_MODE_STEREO),
            .gpio_cfg = {
                .mclk = PIN_I2S_MCLK,
                .bclk = PIN_I2S_BCLK,
                .ws   = PIN_I2S_WS,
                .dout = PIN_I2S_DOUT,
                .din  = PIN_I2S_DIN,
                .invert_flags = {
                    .mclk_inv = false,
                    .bclk_inv = false,
                    .ws_inv   = false,
                },
            },
        };
        std_cfg.clk_cfg.mclk_multiple = I2S_MCLK_MULTIPLE_256;

        err = i2s_channel_init_std_mode(s_tx_chan, &std_cfg);
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "i2s_channel_init_std_mode failed: 0x%x", (unsigned)err);
            return err;
        }
        err = i2s_channel_enable(s_tx_chan);
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "i2s_channel_enable failed: 0x%x", (unsigned)err);
            return err;
        }

        s_es8311 = es8311_create(I2C_PORT_NUM, ES8311_ADDRRES_0);
        if (!s_es8311) {
            ESP_LOGE(TAG, "es8311_create failed");
            return ESP_FAIL;
        }

        es8311_clock_config_t es_clk = {
            .mclk_inverted = false,
            .sclk_inverted = false,
            .mclk_from_mclk_pin = true,
            .mclk_frequency = (int)(sample_rate * 256),
            .sample_frequency = (int)sample_rate,
        };
        err = es8311_init(s_es8311, &es_clk, ES8311_RESOLUTION_16, ES8311_RESOLUTION_16);
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "es8311_init failed: 0x%x", (unsigned)err);
            return err;
        }
        es8311_microphone_config(s_es8311, false);
        es8311_voice_volume_set(s_es8311, s_volume, NULL);

        s_cur_rate = sample_rate;
        s_hw_ready = true;
        ESP_LOGI(TAG, "ES8311 + I2S ready (%lu Hz, vol=%d)", (unsigned long)sample_rate, s_volume);
        return ESP_OK;
    }

    if (s_cur_rate != sample_rate) {
        i2s_channel_disable(s_tx_chan);
        i2s_std_clk_config_t clk_cfg = I2S_STD_CLK_DEFAULT_CONFIG(sample_rate);
        clk_cfg.mclk_multiple = I2S_MCLK_MULTIPLE_256;
        i2s_channel_reconfig_std_clock(s_tx_chan, &clk_cfg);
        i2s_channel_enable(s_tx_chan);
        es8311_sample_frequency_config(s_es8311, (int)(sample_rate * 256), (int)sample_rate);
        s_cur_rate = sample_rate;
    }
    return ESP_OK;
}

static void write_silence_and_mute_pa(void) {
    wroom_bt_pcm_clear();
    audio_resampler_reset();
    if (s_tx_chan && s_pa_on) {
        int16_t zeros[256] = {0};
        size_t written = 0;
        for (int i = 0; i < 4; i++) {
            i2s_channel_write(s_tx_chan, zeros, sizeof(zeros), &written, pdMS_TO_TICKS(50));
        }
    }
    pa_enable(false);
}

#define BT_TARGET_RATE      44100U
#define BT_OUT_CHUNK_FRAMES 256U

static inline int16_t clamp_s16(int32_t v) {
    if (v > 32767) return 32767;
    if (v < -32768) return -32768;
    return (int16_t)v;
}

static void bt_push_blocking(const int16_t *stereo_44k1, size_t frames, volatile bool *stop_flag) {
    size_t sent = 0;
    int wait_loops = 0;
    while (sent < frames && wroom_bt_is_connected()) {
        if (stop_flag && *stop_flag) break;
        size_t n = wroom_bt_pcm_write(stereo_44k1 + sent * 2U, frames - sent);
        if (n > 0) {
            sent += n;
            wait_loops = 0;
        } else {
            if (++wait_loops > 100) break; // ~400 ms safety timeout if BT link stalls
            vTaskDelay(pdMS_TO_TICKS(4));
        }
    }
}

static bool audio_output_frames(
    const int16_t *stereo_in,
    size_t frames,
    uint32_t src_rate,
    volatile bool *stop_flag
) {
    if (!stereo_in || frames == 0) return true;
    if (src_rate < 8000) src_rate = 8000;
    if (src_rate > 96000) src_rate = 96000;

    if (wroom_bt_is_connected()) {
        if (s_pa_on) {
            pa_enable(false);
        }
        int32_t vol = s_volume;
        int16_t out_chunk[BT_OUT_CHUNK_FRAMES * 2];

        if (src_rate == BT_TARGET_RATE) {
            s_rs_rate = BT_TARGET_RATE;
            s_rs_has_prev = false;
            size_t idx = 0;
            while (idx < frames) {
                size_t blk = frames - idx;
                if (blk > BT_OUT_CHUNK_FRAMES) blk = BT_OUT_CHUNK_FRAMES;
                for (size_t i = 0; i < blk * 2U; i++) {
                    out_chunk[i] = clamp_s16(((int32_t)stereo_in[idx * 2U + i] * vol) / 100);
                }
                bt_push_blocking(out_chunk, blk, stop_flag);
                idx += blk;
                if (stop_flag && *stop_flag) break;
            }
            return true;
        }

        if (s_rs_rate != src_rate) {
            audio_resampler_reset();
            s_rs_rate = src_rate;
        }

        uint32_t step_fp = (uint32_t)(((uint64_t)src_rate << 16) / (uint64_t)BT_TARGET_RATE);
        if (step_fp == 0) step_fp = 1;

        size_t idx = 0;
        size_t out_n = 0;
        if (!s_rs_has_prev) {
            s_rs_prev_l = stereo_in[0];
            s_rs_prev_r = stereo_in[1];
            s_rs_pos_fp = 0;
            s_rs_has_prev = true;
        }

        while (idx < frames) {
            int32_t cur_l = stereo_in[idx * 2U];
            int32_t cur_r = stereo_in[idx * 2U + 1U];
            while (s_rs_pos_fp < 65536U) {
                int32_t frac = (int32_t)s_rs_pos_fp;
                int32_t l = s_rs_prev_l + (((cur_l - s_rs_prev_l) * frac) >> 16);
                int32_t r = s_rs_prev_r + (((cur_r - s_rs_prev_r) * frac) >> 16);
                out_chunk[out_n * 2U]      = clamp_s16((l * vol) / 100);
                out_chunk[out_n * 2U + 1U] = clamp_s16((r * vol) / 100);
                out_n++;
                if (out_n == BT_OUT_CHUNK_FRAMES) {
                    bt_push_blocking(out_chunk, out_n, stop_flag);
                    out_n = 0;
                }
                s_rs_pos_fp += step_fp;
            }
            s_rs_pos_fp -= 65536U;
            s_rs_prev_l = cur_l;
            s_rs_prev_r = cur_r;
            idx++;
            if (stop_flag && *stop_flag) break;
        }

        if (out_n > 0 && !(stop_flag && *stop_flag)) {
            bt_push_blocking(out_chunk, out_n, stop_flag);
        }
        return true;
    }

    if (audio_hw_init(src_rate) != ESP_OK) {
        return false;
    }
    if (!s_pa_on) {
        pa_enable(true);
    }
    size_t written = 0;
    i2s_channel_write(s_tx_chan, stereo_in, frames * 4U, &written, pdMS_TO_TICKS(500));
    return true;
}

typedef struct {
    uint16_t audio_format;
    uint16_t num_channels;
    uint32_t sample_rate;
    uint16_t bits_per_sample;
    uint32_t data_size;
} wav_info_t;

static bool parse_wav_header(FILE *fp, wav_info_t *out) {
    uint8_t riff[12];
    if (fread(riff, 1, 12, fp) != 12) return false;
    if (memcmp(riff, "RIFF", 4) != 0 || memcmp(riff + 8, "WAVE", 4) != 0) return false;

    memset(out, 0, sizeof(*out));
    bool got_fmt = false;

    while (!feof(fp)) {
        uint8_t chdr[8];
        if (fread(chdr, 1, 8, fp) != 8) break;
        uint32_t csize = (uint32_t)chdr[4] | ((uint32_t)chdr[5] << 8) |
                         ((uint32_t)chdr[6] << 16) | ((uint32_t)chdr[7] << 24);

        if (memcmp(chdr, "fmt ", 4) == 0 && csize >= 16) {
            uint8_t fmt[16];
            if (fread(fmt, 1, 16, fp) != 16) return false;
            out->audio_format = (uint16_t)fmt[0] | ((uint16_t)fmt[1] << 8);
            out->num_channels = (uint16_t)fmt[2] | ((uint16_t)fmt[3] << 8);
            out->sample_rate  = (uint32_t)fmt[4] | ((uint32_t)fmt[5] << 8) |
                                ((uint32_t)fmt[6] << 16) | ((uint32_t)fmt[7] << 24);
            out->bits_per_sample = (uint16_t)fmt[14] | ((uint16_t)fmt[15] << 8);
            if (csize > 16) {
                fseek(fp, (long)(csize - 16 + (csize & 1)), SEEK_CUR);
            }
            got_fmt = true;
        } else if (memcmp(chdr, "data", 4) == 0) {
            out->data_size = csize;
            return got_fmt && (out->audio_format == 1 || out->audio_format == 3) &&
                   (out->num_channels == 1 || out->num_channels == 2);
        } else {
            fseek(fp, (long)(csize + (csize & 1)), SEEK_CUR);
        }
    }
    return false;
}

static void stream_wav_file(FILE *fp, const wav_info_t *w) {
    audio_resampler_reset();

    const size_t frames_per_chunk = 512;
    size_t bytes_per_sample = w->bits_per_sample / 8;
    size_t frame_in_bytes = bytes_per_sample * w->num_channels;
    if (frame_in_bytes == 0) {
        return;
    }

    uint8_t *in_buf = malloc(frames_per_chunk * frame_in_bytes);
    int16_t *out_stereo = malloc(frames_per_chunk * 2 * sizeof(int16_t));
    if (!in_buf || !out_stereo) {
        free(in_buf);
        free(out_stereo);
        return;
    }

    uint32_t rem_bytes = w->data_size;
    while (!s_stop_req && rem_bytes > 0) {
        size_t max_in = frames_per_chunk * frame_in_bytes;
        if (max_in > rem_bytes) max_in = rem_bytes;
        size_t got = fread(in_buf, 1, max_in, fp);
        if (got < frame_in_bytes) break;
        rem_bytes -= (uint32_t)got;

        size_t frames = got / frame_in_bytes;
        for (size_t i = 0; i < frames; i++) {
            int16_t ch[2] = {0, 0};
            for (uint16_t c = 0; c < w->num_channels; c++) {
                const uint8_t *p = in_buf + i * frame_in_bytes + c * bytes_per_sample;
                int16_t s16 = 0;
                if (w->audio_format == 1) {
                    if (w->bits_per_sample == 16) {
                        s16 = (int16_t)((uint16_t)p[0] | ((uint16_t)p[1] << 8));
                    } else if (w->bits_per_sample == 8) {
                        s16 = (int16_t)(((int)p[0] - 128) << 8);
                    } else if (w->bits_per_sample == 24) {
                        s16 = (int16_t)((uint16_t)p[1] | ((uint16_t)p[2] << 8));
                    } else if (w->bits_per_sample == 32) {
                        s16 = (int16_t)((uint16_t)p[2] | ((uint16_t)p[3] << 8));
                    }
                } else if (w->audio_format == 3 && w->bits_per_sample == 32) {
                    float fv = 0.0f;
                    memcpy(&fv, p, 4);
                    if (fv > 1.0f) fv = 1.0f;
                    if (fv < -1.0f) fv = -1.0f;
                    s16 = (int16_t)(fv * 32767.0f);
                }
                ch[c] = s16;
            }
            out_stereo[i * 2]     = ch[0];
            out_stereo[i * 2 + 1] = (w->num_channels == 2) ? ch[1] : ch[0];
        }

        if (!audio_output_frames(out_stereo, frames, w->sample_rate, &s_stop_req)) {
            break;
        }
    }

    free(in_buf);
    free(out_stereo);
    write_silence_and_mute_pa();
}

static void stream_mp3_file(FILE *fp) {
    mp3dec_t *dec = malloc(sizeof(mp3dec_t));
    const size_t in_cap = 16384;
    uint8_t *in_buf = malloc(in_cap);
    mp3d_sample_t *pcm = malloc(MINIMP3_MAX_SAMPLES_PER_FRAME * sizeof(mp3d_sample_t));
    int16_t *stereo_tmp = malloc(1152 * 2 * sizeof(int16_t));

    if (!dec || !in_buf || !pcm || !stereo_tmp) {
        free(dec);
        free(in_buf);
        free(pcm);
        free(stereo_tmp);
        return;
    }

    mp3dec_init(dec);

    // Пропуск ID3v2 тегу на початку MP3, якщо є
    uint8_t id3[10];
    if (fread(id3, 1, 10, fp) == 10) {
        if (memcmp(id3, "ID3", 3) == 0) {
            uint32_t tag_sz = ((uint32_t)(id3[6] & 0x7F) << 21) |
                              ((uint32_t)(id3[7] & 0x7F) << 14) |
                              ((uint32_t)(id3[8] & 0x7F) << 7)  |
                              (uint32_t)(id3[9] & 0x7F);
            fseek(fp, (long)(10 + tag_sz), SEEK_SET);
        } else {
            fseek(fp, 0, SEEK_SET);
        }
    } else {
        fseek(fp, 0, SEEK_SET);
    }

    size_t filled = 0;
    bool eof_reached = false;
    bool hw_started = false;

    while (!s_stop_req) {
        if (!eof_reached && filled < in_cap / 2) {
            size_t n = fread(in_buf + filled, 1, in_cap - filled, fp);
            if (n == 0) {
                eof_reached = true;
            } else {
                filled += n;
            }
        }
        if (filled == 0) break;

        mp3dec_frame_info_t info;
        int samples = mp3dec_decode_frame(dec, in_buf, (int)filled, pcm, &info);
        if (info.frame_bytes > 0) {
            filled -= (size_t)info.frame_bytes;
            if (filled > 0) {
                memmove(in_buf, in_buf + info.frame_bytes, filled);
            }
        } else if (eof_reached) {
            break;
        } else if (filled == in_cap) {
            // Пошкоджений блок — зсуваємо буфер для пошуку наступного sync-слова
            memmove(in_buf, in_buf + 1024, filled - 1024);
            filled -= 1024;
            continue;
        }

        if (samples > 0 && info.hz > 0) {
            hw_started = true;
            if (info.channels == 2) {
                if (!audio_output_frames(pcm, (size_t)samples, (uint32_t)info.hz, &s_stop_req)) {
                    break;
                }
            } else {
                for (int i = 0; i < samples; i++) {
                    stereo_tmp[i * 2]     = pcm[i];
                    stereo_tmp[i * 2 + 1] = pcm[i];
                }
                if (!audio_output_frames(stereo_tmp, (size_t)samples, (uint32_t)info.hz, &s_stop_req)) {
                    break;
                }
            }
        }
    }

    if (hw_started) {
        write_silence_and_mute_pa();
    }
    free(dec);
    free(in_buf);
    free(pcm);
    free(stereo_tmp);
}

static void audio_file_task(void *arg) {
    FILE *fp = fopen(s_play_path, "rb");
    if (!fp) {
        ESP_LOGE(TAG, "Cannot open %s", s_play_path);
        s_playing = false;
        vTaskDelete(NULL);
        return;
    }

    const char *ext = strrchr(s_play_path, '.');
    if (ext && strcasecmp(ext, ".mp3") == 0) {
        ESP_LOGI(TAG, "Playing MP3: %s", s_play_path);
        stream_mp3_file(fp);
    } else {
        wav_info_t wav;
        if (parse_wav_header(fp, &wav)) {
            ESP_LOGI(TAG, "Playing WAV: %s (%lu Hz, %u-bit, %u ch)",
                     s_play_path, (unsigned long)wav.sample_rate, wav.bits_per_sample, wav.num_channels);
            stream_wav_file(fp, &wav);
        } else {
            // Якщо розширення нестандартне, пробуємо MP3 як fallback
            fseek(fp, 0, SEEK_SET);
            stream_mp3_file(fp);
        }
    }

    fclose(fp);
    s_playing = false;
    ESP_LOGI(TAG, "Playback finished");
    vTaskDelete(NULL);
}

static void audio_beep_task(void *arg) {
    (void)arg;
    audio_resampler_reset();
    const float freqs[3] = { 523.25f, 659.25f, 783.99f };
    int16_t buf[512 * 2];
    for (int n = 0; n < 3 && !s_stop_req; n++) {
        float phase = 0.0f;
        float step = 2.0f * 3.14159265f * freqs[n] / 44100.0f;
        for (int blk = 0; blk < 9 && !s_stop_req; blk++) {
            for (int i = 0; i < 512; i++) {
                int16_t s = (int16_t)(sinf(phase) * 11000.0f);
                phase += step;
                buf[i * 2] = s;
                buf[i * 2 + 1] = s;
            }
            if (!audio_output_frames(buf, 512, 44100, &s_stop_req)) {
                s_stop_req = true;
                break;
            }
        }
    }
    write_silence_and_mute_pa();
    s_playing = false;
    vTaskDelete(NULL);
}

void audio_request_stop_async(void) {
    if (s_playing) {
        s_stop_req = true;
    }
}

void audio_stop(void) {
    if (!s_playing) return;
    s_stop_req = true;
    for (int i = 0; i < 100 && s_playing; i++) {
        vTaskDelay(pdMS_TO_TICKS(10));
    }
}

bool audio_is_playing(void) {
    return s_playing;
}

int audio_set_volume(int vol_0_to_100) {
    if (vol_0_to_100 < 0) vol_0_to_100 = 0;
    if (vol_0_to_100 > 100) vol_0_to_100 = 100;
    s_volume = vol_0_to_100;
    if (s_hw_ready && s_es8311) {
        es8311_voice_volume_set(s_es8311, s_volume, NULL);
    }
    return s_volume;
}

int audio_get_volume(void) {
    return s_volume;
}

int audio_play_beep(void) {
    audio_sfx_mixer_stop();
    audio_stop();
    s_stop_req = false;
    s_playing = true;
    if (xTaskCreate(audio_beep_task, "aud_beep", 6144, NULL, 6, NULL) != pdPASS) {
        s_playing = false;
        return -1;
    }
    return 0;
}

int audio_play_file(const char *full_path, char *out_msg, int msg_len) {
    if (!full_path || full_path[0] == '\0') return -1;
    audio_sfx_mixer_stop();
    audio_stop();

    FILE *test = fopen(full_path, "rb");
    if (!test) {
        if (out_msg && msg_len > 0) {
            snprintf(out_msg, (size_t)msg_len, "File not found: %s", full_path);
        }
        return -2;
    }
    fclose(test);

    strncpy(s_play_path, full_path, sizeof(s_play_path) - 1);
    s_play_path[sizeof(s_play_path) - 1] = '\0';
    s_stop_req = false;
    s_playing = true;

    if (xTaskCreate(audio_file_task, "aud_play", 8192, NULL, 6, NULL) != pdPASS) {
        s_playing = false;
        if (out_msg && msg_len > 0) {
            snprintf(out_msg, (size_t)msg_len, "Failed to start audio task");
        }
        return -3;
    }

    if (out_msg && msg_len > 0) {
        const char *base = strrchr(full_path, '/');
        const char *sink = wroom_bt_is_connected() ? " [BT]" : "";
        snprintf(out_msg, (size_t)msg_len, "Playing%s: %s (vol %d%%)",
                 sink, base ? base + 1 : full_path, s_volume);
    }
    return 0;
}

// ============================================================================
// Low-latency 8-voice PCM8 stereo SFX mixer for Doom (22050 Hz -> ES8311 I2S)
// ============================================================================

#define SFX_MIX_RATE     22050
#define SFX_MAX_VOICES   8
#define SFX_CHUNK_FRAMES 256

typedef struct {
    const uint8_t *data;
    uint32_t len;
    uint32_t pos_fp;
    uint32_t step_fp;
    uint16_t vol_l;
    uint16_t vol_r;
    uint32_t gen;
    bool active;
} sfx_voice_t;

static portMUX_TYPE s_sfx_mux = portMUX_INITIALIZER_UNLOCKED;
static sfx_voice_t s_voices[SFX_MAX_VOICES];
static uint32_t s_voice_gen = 1;
static volatile bool s_sfx_running = false;
static volatile bool s_sfx_stop_req = false;

static SemaphoreHandle_t s_music_lock = NULL;
static audio_music_render_cb_t s_music_cb = NULL;
static void *s_music_ctx = NULL;

static void ensure_music_lock(void) {
    if (!s_music_lock) {
        static portMUX_TYPE s_init_mux = portMUX_INITIALIZER_UNLOCKED;
        SemaphoreHandle_t created = xSemaphoreCreateMutex();
        portENTER_CRITICAL(&s_init_mux);
        if (!s_music_lock) {
            s_music_lock = created;
            created = NULL;
        }
        portEXIT_CRITICAL(&s_init_mux);
        if (created) {
            vSemaphoreDelete(created);
        }
    }
}

void audio_sfx_set_music_cb(audio_music_render_cb_t cb, void *ctx) {
    ensure_music_lock();
    if (s_music_lock) {
        xSemaphoreTake(s_music_lock, portMAX_DELAY);
    }
    s_music_cb = cb;
    s_music_ctx = ctx;
    if (s_music_lock) {
        xSemaphoreGive(s_music_lock);
    }
}

static void audio_sfx_task(void *arg) {
    (void)arg;
    int16_t mix_buf[SFX_CHUNK_FRAMES * 2];
    sfx_voice_t local[SFX_MAX_VOICES];
    bool pa_on = false;
    uint32_t idle_ticks = 0;

    while (!s_sfx_stop_req) {
        bool music_active = false;
        if (s_music_lock && xSemaphoreTake(s_music_lock, pdMS_TO_TICKS(5)) == pdTRUE) {
            if (s_music_cb) {
                music_active = s_music_cb(mix_buf, SFX_CHUNK_FRAMES, s_music_ctx);
            }
            xSemaphoreGive(s_music_lock);
        }
        if (!music_active) {
            memset(mix_buf, 0, sizeof(mix_buf));
        }

        portENTER_CRITICAL(&s_sfx_mux);
        memcpy(local, s_voices, sizeof(local));
        portEXIT_CRITICAL(&s_sfx_mux);

        int active_cnt = 0;
        for (int v = 0; v < SFX_MAX_VOICES; v++) {
            if (local[v].active) {
                active_cnt++;
            }
        }

        if (active_cnt > 0 || music_active) {
            idle_ticks = 0;

            if (active_cnt > 0) {
                for (int f = 0; f < SFX_CHUNK_FRAMES; f++) {
                    int32_t acc_l = (int32_t)mix_buf[f * 2];
                    int32_t acc_r = (int32_t)mix_buf[f * 2 + 1];
                    for (int v = 0; v < SFX_MAX_VOICES; v++) {
                        if (!local[v].active) continue;
                        uint32_t idx = local[v].pos_fp >> 16;
                        if (idx < local[v].len) {
                            int32_t s = (int32_t)local[v].data[idx] - 128;
                            acc_l += s * (int32_t)local[v].vol_l;
                            acc_r += s * (int32_t)local[v].vol_r;
                            local[v].pos_fp += local[v].step_fp;
                            if ((local[v].pos_fp >> 16) >= local[v].len) {
                                local[v].active = false;
                            }
                        } else {
                            local[v].active = false;
                        }
                    }
                    if (acc_l > 32767) acc_l = 32767;
                    if (acc_l < -32767) acc_l = -32767;
                    if (acc_r > 32767) acc_r = 32767;
                    if (acc_r < -32767) acc_r = -32767;
                    mix_buf[f * 2]     = (int16_t)acc_l;
                    mix_buf[f * 2 + 1] = (int16_t)acc_r;
                }

                portENTER_CRITICAL(&s_sfx_mux);
                for (int v = 0; v < SFX_MAX_VOICES; v++) {
                    if (s_voices[v].active && s_voices[v].gen == local[v].gen) {
                        s_voices[v].pos_fp = local[v].pos_fp;
                        s_voices[v].active = local[v].active;
                    }
                }
                portEXIT_CRITICAL(&s_sfx_mux);
            }

            audio_output_frames(mix_buf, SFX_CHUNK_FRAMES, SFX_MIX_RATE, &s_sfx_stop_req);
            pa_on = s_pa_on;
        } else {
            if (wroom_bt_is_connected()) {
                if (pa_on || s_pa_on) {
                    pa_enable(false);
                    pa_on = false;
                }
                audio_resampler_reset();
                vTaskDelay(pdMS_TO_TICKS(5));
            } else if (idle_ticks < 3 && s_tx_chan) {
                memset(mix_buf, 0, sizeof(mix_buf));
                size_t written = 0;
                i2s_channel_write(s_tx_chan, mix_buf, sizeof(mix_buf), &written, pdMS_TO_TICKS(50));
                idle_ticks++;
            } else {
                if (pa_on && idle_ticks >= 250) {
                    pa_enable(false);
                    pa_on = false;
                }
                if (idle_ticks < 1000) {
                    idle_ticks++;
                }
                vTaskDelay(pdMS_TO_TICKS(5));
            }
        }
    }

    write_silence_and_mute_pa();
    s_sfx_running = false;
    vTaskDelete(NULL);
}

int audio_sfx_mixer_start(void) {
    ensure_music_lock();
    if (s_sfx_running) {
        return 0;
    }
    audio_stop();
    audio_resampler_reset();
    if (!wroom_bt_is_connected()) {
        if (audio_hw_init(SFX_MIX_RATE) != ESP_OK) {
            return -1;
        }
    }

    portENTER_CRITICAL(&s_sfx_mux);
    memset(s_voices, 0, sizeof(s_voices));
    portEXIT_CRITICAL(&s_sfx_mux);

    s_sfx_stop_req = false;
    s_sfx_running = true;
    if (xTaskCreatePinnedToCore(audio_sfx_task, "aud_sfx", 8192, NULL, 6, NULL, 0) != pdPASS) {
        s_sfx_running = false;
        return -2;
    }
    return 0;
}

void audio_sfx_mixer_stop(void) {
    if (!s_sfx_running) {
        return;
    }
    s_sfx_stop_req = true;
    for (int i = 0; i < 100 && s_sfx_running; i++) {
        vTaskDelay(pdMS_TO_TICKS(10));
    }
    portENTER_CRITICAL(&s_sfx_mux);
    memset(s_voices, 0, sizeof(s_voices));
    portEXIT_CRITICAL(&s_sfx_mux);
}

void audio_sfx_submit(
    const uint8_t *pcm8,
    uint32_t len,
    uint32_t rate_hz,
    uint8_t vol_l,
    uint8_t vol_r
) {
    if (!pcm8 || len == 0 || !s_sfx_running || (vol_l == 0 && vol_r == 0)) {
        return;
    }
    if (rate_hz < 4000) rate_hz = 4000;
    if (rate_hz > 48000) rate_hz = 48000;

    uint32_t step_fp = (uint32_t)(((uint64_t)rate_hz << 16) / (uint64_t)SFX_MIX_RATE);
    if (step_fp == 0) step_fp = 1;

    portENTER_CRITICAL(&s_sfx_mux);
    int chosen = -1;
    uint32_t smallest_rem = 0xFFFFFFFFU;
    for (int i = 0; i < SFX_MAX_VOICES; i++) {
        if (!s_voices[i].active) {
            chosen = i;
            break;
        }
        uint32_t cur = s_voices[i].pos_fp >> 16;
        uint32_t rem = (cur < s_voices[i].len) ? (s_voices[i].len - cur) : 0;
        if (rem < smallest_rem) {
            smallest_rem = rem;
            chosen = i;
        }
    }
    if (chosen >= 0) {
        s_voices[chosen].data = pcm8;
        s_voices[chosen].len = len;
        s_voices[chosen].pos_fp = 0;
        s_voices[chosen].step_fp = step_fp;
        s_voices[chosen].vol_l = (uint16_t)vol_l;
        s_voices[chosen].vol_r = (uint16_t)vol_r;
        s_voices[chosen].gen = ++s_voice_gen;
        s_voices[chosen].active = true;
    }
    portEXIT_CRITICAL(&s_sfx_mux);
}
