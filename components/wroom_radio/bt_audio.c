#include "wroom_radio.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <inttypes.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "freertos/event_groups.h"
#include "freertos/semphr.h"
#include "freertos/timers.h"
#include "esp_log.h"
#include "esp_heap_caps.h"
#include "esp_bt_main.h"
#include "esp_bt_device.h"
#include "esp_gap_bt_api.h"
#include "esp_a2dp_api.h"
#include "esp_avrc_api.h"
#include "esp_bluedroid_hci.h"
#include "esp_hosted.h"
#include "esp_hosted_bluedroid.h"

static const char *TAG = "BT_AUDIO";

#define BT_DEVICE_NAME       "P4-Cyberdeck"
#define BT_MAX_SCAN_DEVS     16
#define BT_PCM_CAP_FRAMES    4096U
#define BT_PCM_CAP_BYTES     (BT_PCM_CAP_FRAMES * 4U)

#define BIT_BT_PROF_READY    BIT0
#define BIT_BT_SCAN_DONE     BIT1
#define BIT_BT_RMT_NAME_DONE BIT2
#define BIT_BT_CONNECTED     BIT3
#define BIT_BT_DISCONNECTED  BIT4
#define BIT_BT_CONN_FAIL     BIT5
#define BIT_BT_SAVE_DEV      BIT6

static SemaphoreHandle_t s_init_lock = NULL;
static SemaphoreHandle_t s_scan_lock = NULL;
static EventGroupHandle_t s_bt_ev = NULL;
static TimerHandle_t s_media_tmr = NULL;

static volatile bool s_bt_inited = false;
static volatile bool s_bt_discovering = false;
static volatile bool s_bt_connecting = false;
static volatile bool s_bt_connected = false;
static volatile bool s_bt_media_starting = false;
static volatile bool s_bt_media_started = false;

static uint8_t s_peer_bda[6] = {0};
static char s_peer_bda_str[18] = "";
static char s_peer_name[65] = "";
static char s_hint_name[65] = "";
static uint8_t s_hint_bda[6] = {0};

static wroom_bt_entry_t s_scan_devs[BT_MAX_SCAN_DEVS];
static int s_scan_count = 0;

static portMUX_TYPE s_pcm_mux = portMUX_INITIALIZER_UNLOCKED;
static uint8_t *s_pcm_ring = NULL;
static size_t s_pcm_r = 0;
static size_t s_pcm_w = 0;
static size_t s_pcm_used = 0;

static void format_bda(const uint8_t bda[6], char out[18]) {
    snprintf(out, 18, "%02x:%02x:%02x:%02x:%02x:%02x",
             bda[0], bda[1], bda[2], bda[3], bda[4], bda[5]);
}

static bool extract_eir_name(uint8_t *eir, char *out_name, size_t max_len) {
    if (!eir || !out_name || max_len < 2) return false;
    uint8_t len = 0;
    uint8_t *p = esp_bt_gap_resolve_eir_data(eir, ESP_BT_EIR_TYPE_CMPL_LOCAL_NAME, &len);
    if (!p) {
        p = esp_bt_gap_resolve_eir_data(eir, ESP_BT_EIR_TYPE_SHORT_LOCAL_NAME, &len);
    }
    if (!p || len == 0) return false;
    size_t copy_len = len < (max_len - 1) ? len : (max_len - 1);
    memcpy(out_name, p, copy_len);
    out_name[copy_len] = '\0';
    return true;
}

static void upsert_scan_device(const uint8_t bda[6], const char *name, int8_t rssi, bool has_rssi, uint32_t cod, bool has_cod) {
    if (!s_scan_lock) return;
    xSemaphoreTake(s_scan_lock, portMAX_DELAY);

    int idx = -1;
    for (int i = 0; i < s_scan_count; i++) {
        if (memcmp(s_scan_devs[i].bda, bda, 6) == 0) {
            idx = i;
            break;
        }
    }
    if (idx < 0 && s_scan_count < BT_MAX_SCAN_DEVS) {
        idx = s_scan_count++;
        memset(&s_scan_devs[idx], 0, sizeof(wroom_bt_entry_t));
        memcpy(s_scan_devs[idx].bda, bda, 6);
        format_bda(bda, s_scan_devs[idx].bda_str);
        s_scan_devs[idx].rssi = -99;
    }

    if (idx >= 0) {
        if (name && name[0] != '\0') {
            strncpy(s_scan_devs[idx].name, name, sizeof(s_scan_devs[idx].name) - 1);
            s_scan_devs[idx].name[sizeof(s_scan_devs[idx].name) - 1] = '\0';
        }
        if (has_rssi) {
            s_scan_devs[idx].rssi = rssi;
        }
        if (has_cod && esp_bt_gap_is_valid_cod(cod)) {
            uint32_t srvc = esp_bt_gap_get_cod_srvc(cod);
            uint32_t major = esp_bt_gap_get_cod_major_dev(cod);
            if ((srvc & (ESP_BT_COD_SRVC_RENDERING | ESP_BT_COD_SRVC_AUDIO)) ||
                major == ESP_BT_COD_MAJOR_DEV_AV) {
                s_scan_devs[idx].is_audio = 1;
            }
        }
    }

    if (s_bt_connected && memcmp(s_peer_bda, bda, 6) == 0 && name && name[0] != '\0') {
        if (strcmp(s_peer_name, name) != 0) {
            strncpy(s_peer_name, name, sizeof(s_peer_name) - 1);
            s_peer_name[sizeof(s_peer_name) - 1] = '\0';
            if (s_bt_ev) {
                xEventGroupSetBits(s_bt_ev, BIT_BT_SAVE_DEV);
            }
        }
    }

    xSemaphoreGive(s_scan_lock);
}

static bool lookup_known_name(const uint8_t bda[6], char *out_name, size_t max_len) {
    if (!out_name || max_len == 0) return false;
    if (memcmp(s_hint_bda, bda, 6) == 0 && s_hint_name[0] != '\0') {
        snprintf(out_name, max_len, "%s", s_hint_name);
        return true;
    }
    bool found = false;
    if (s_scan_lock) {
        xSemaphoreTake(s_scan_lock, portMAX_DELAY);
        for (int i = 0; i < s_scan_count; i++) {
            if (memcmp(s_scan_devs[i].bda, bda, 6) == 0 && s_scan_devs[i].name[0] != '\0') {
                snprintf(out_name, max_len, "%s", s_scan_devs[i].name);
                found = true;
                break;
            }
        }
        xSemaphoreGive(s_scan_lock);
    }
    return found;
}

static void media_timer_cb(TimerHandle_t xTimer) {
    (void)xTimer;
    if (!s_bt_connected) {
        xTimerStop(s_media_tmr, 0);
        return;
    }
    if (s_bt_media_started) {
        xTimerStop(s_media_tmr, 0);
        return;
    }
    if (!s_bt_media_starting) {
        esp_a2d_media_ctrl(ESP_A2D_MEDIA_CTRL_CHECK_SRC_RDY);
    }
}

static void bt_gap_cb(esp_bt_gap_cb_event_t event, esp_bt_gap_cb_param_t *param) {
    if (!param) return;

    switch (event) {
    case ESP_BT_GAP_DISC_RES_EVT: {
        uint32_t cod = 0;
        bool has_cod = false;
        int8_t rssi = -99;
        bool has_rssi = false;
        char name[65] = "";

        for (int i = 0; i < param->disc_res.num_prop; i++) {
            esp_bt_gap_dev_prop_t *p = param->disc_res.prop + i;
            if (!p || !p->val) continue;
            switch (p->type) {
            case ESP_BT_GAP_DEV_PROP_COD:
                cod = *(uint32_t *)(p->val);
                has_cod = true;
                break;
            case ESP_BT_GAP_DEV_PROP_RSSI:
                rssi = *(int8_t *)(p->val);
                has_rssi = true;
                break;
            case ESP_BT_GAP_DEV_PROP_BDNAME: {
                size_t len = (size_t)p->len;
                if (len >= sizeof(name)) len = sizeof(name) - 1;
                memcpy(name, p->val, len);
                name[len] = '\0';
                break;
            }
            case ESP_BT_GAP_DEV_PROP_EIR:
                if (name[0] == '\0') {
                    extract_eir_name((uint8_t *)p->val, name, sizeof(name));
                }
                break;
            default:
                break;
            }
        }
        upsert_scan_device(param->disc_res.bda, name, rssi, has_rssi, cod, has_cod);
        break;
    }

    case ESP_BT_GAP_DISC_STATE_CHANGED_EVT:
        if (param->disc_st_chg.state == ESP_BT_GAP_DISCOVERY_STARTED) {
            s_bt_discovering = true;
            if (s_bt_ev) xEventGroupClearBits(s_bt_ev, BIT_BT_SCAN_DONE);
        } else if (param->disc_st_chg.state == ESP_BT_GAP_DISCOVERY_STOPPED) {
            s_bt_discovering = false;
            if (s_bt_ev) xEventGroupSetBits(s_bt_ev, BIT_BT_SCAN_DONE);
        }
        break;

    case ESP_BT_GAP_READ_REMOTE_NAME_EVT:
        if (param->read_rmt_name.stat == ESP_BT_STATUS_SUCCESS &&
            param->read_rmt_name.rmt_name[0] != '\0') {
            upsert_scan_device(
                param->read_rmt_name.bda,
                (const char *)param->read_rmt_name.rmt_name,
                0,
                false,
                0,
                false
            );
        }
        if (s_bt_ev) xEventGroupSetBits(s_bt_ev, BIT_BT_RMT_NAME_DONE);
        break;

    case ESP_BT_GAP_AUTH_CMPL_EVT:
        if (param->auth_cmpl.stat == ESP_BT_STATUS_SUCCESS) {
            ESP_LOGI(TAG, "BT auth success: %s", (const char *)param->auth_cmpl.device_name);
            if (param->auth_cmpl.device_name[0] != '\0') {
                upsert_scan_device(
                    param->auth_cmpl.bda,
                    (const char *)param->auth_cmpl.device_name,
                    0,
                    false,
                    0,
                    false
                );
            }
        } else {
            ESP_LOGW(TAG, "BT auth failed: status=%d", (int)param->auth_cmpl.stat);
        }
        break;

    case ESP_BT_GAP_PIN_REQ_EVT: {
        esp_bt_pin_code_t pin_code = {0};
        if (param->pin_req.min_16_digit) {
            esp_bt_gap_pin_reply(param->pin_req.bda, true, 16, pin_code);
        } else {
            pin_code[0] = '0';
            pin_code[1] = '0';
            pin_code[2] = '0';
            pin_code[3] = '0';
            esp_bt_gap_pin_reply(param->pin_req.bda, true, 4, pin_code);
        }
        break;
    }

    case ESP_BT_GAP_CFM_REQ_EVT:
        esp_bt_gap_ssp_confirm_reply(param->cfm_req.bda, true);
        break;

    case ESP_BT_GAP_KEY_REQ_EVT:
        esp_bt_gap_ssp_passkey_reply(param->key_req.bda, true, 0);
        break;

    default:
        break;
    }
}

static void bt_avrc_ct_cb(esp_avrc_ct_cb_event_t event, esp_avrc_ct_cb_param_t *param) {
    (void)param;
    if (event == ESP_AVRC_CT_METADATA_RSP_EVT && param && param->meta_rsp.attr_text) {
        free(param->meta_rsp.attr_text);
    }
}

static void bt_avrc_tg_cb(esp_avrc_tg_cb_event_t event, esp_avrc_tg_cb_param_t *param) {
    if (!param) return;
    if (event == ESP_AVRC_TG_PASSTHROUGH_CMD_EVT &&
        param->psth_cmd.key_state == ESP_AVRC_PT_CMD_STATE_PRESSED) {
        switch (param->psth_cmd.key_code) {
        case ESP_AVRC_PT_CMD_PAUSE:
        case ESP_AVRC_PT_CMD_STOP:
            audio_request_stop_async();
            break;
        case ESP_AVRC_PT_CMD_VOL_UP:
            audio_set_volume(audio_get_volume() + 5);
            break;
        case ESP_AVRC_PT_CMD_VOL_DOWN:
            audio_set_volume(audio_get_volume() - 5);
            break;
        default:
            break;
        }
    }
}

static int32_t bt_a2d_data_cb(uint8_t *buf, int32_t len) {
    if (len < 0 || !buf) {
        wroom_bt_pcm_clear();
        return 0;
    }
    if (len == 0) {
        return 0;
    }

    size_t want = (size_t)len;
    size_t copied = 0;

    if (s_pcm_ring) {
        portENTER_CRITICAL(&s_pcm_mux);
        size_t avail = s_pcm_used & ~3U;
        size_t take = (want & ~3U) < avail ? (want & ~3U) : avail;
        if (take > 0) {
            size_t first = BT_PCM_CAP_BYTES - s_pcm_r;
            if (first > take) first = take;
            memcpy(buf, s_pcm_ring + s_pcm_r, first);
            if (take > first) {
                memcpy(buf + first, s_pcm_ring, take - first);
            }
            s_pcm_r = (s_pcm_r + take) % BT_PCM_CAP_BYTES;
            s_pcm_used -= take;
            copied = take;
        }
        portEXIT_CRITICAL(&s_pcm_mux);
    }

    if (copied < want) {
        memset(buf + copied, 0, want - copied);
    }
    return len;
}

static void bt_a2d_cb(esp_a2d_cb_event_t event, esp_a2d_cb_param_t *param) {
    if (!param) return;

    switch (event) {
    case ESP_A2D_PROF_STATE_EVT:
        if (param->a2d_prof_stat.init_state == ESP_A2D_INIT_SUCCESS) {
            ESP_LOGI(TAG, "A2DP Source profile initialized");
            if (s_bt_ev) xEventGroupSetBits(s_bt_ev, BIT_BT_PROF_READY);
        }
        break;

    case ESP_A2D_CONNECTION_STATE_EVT:
        if (param->conn_stat.state == ESP_A2D_CONNECTION_STATE_CONNECTED) {
            memcpy(s_peer_bda, param->conn_stat.remote_bda, 6);
            format_bda(s_peer_bda, s_peer_bda_str);
            if (!lookup_known_name(s_peer_bda, s_peer_name, sizeof(s_peer_name))) {
                snprintf(s_peer_name, sizeof(s_peer_name), "%s", s_peer_bda_str);
                esp_bt_gap_read_remote_name(s_peer_bda);
            }

            wroom_bt_pcm_clear();
            s_bt_connected = true;
            s_bt_connecting = false;
            s_bt_media_starting = false;
            s_bt_media_started = false;

            ESP_LOGI(TAG, "A2DP connected: %s [%s]", s_peer_name, s_peer_bda_str);
            if (s_bt_ev) {
                xEventGroupClearBits(s_bt_ev, BIT_BT_DISCONNECTED | BIT_BT_CONN_FAIL);
                xEventGroupSetBits(s_bt_ev, BIT_BT_CONNECTED | BIT_BT_SAVE_DEV);
            }

            esp_a2d_media_ctrl(ESP_A2D_MEDIA_CTRL_CHECK_SRC_RDY);
            if (s_media_tmr) {
                xTimerStart(s_media_tmr, 0);
            }
        } else if (param->conn_stat.state == ESP_A2D_CONNECTION_STATE_DISCONNECTED) {
            bool was_connecting = s_bt_connecting;
            s_bt_connected = false;
            s_bt_connecting = false;
            s_bt_media_starting = false;
            s_bt_media_started = false;
            if (s_media_tmr) {
                xTimerStop(s_media_tmr, 0);
            }
            wroom_bt_pcm_clear();
            ESP_LOGI(TAG, "A2DP disconnected (rsn=%d)", (int)param->conn_stat.disc_rsn);
            if (s_bt_ev) {
                xEventGroupClearBits(s_bt_ev, BIT_BT_CONNECTED);
                EventBits_t set_bits = BIT_BT_DISCONNECTED;
                if (was_connecting) {
                    set_bits |= BIT_BT_CONN_FAIL;
                }
                xEventGroupSetBits(s_bt_ev, set_bits);
            }
        }
        break;

    case ESP_A2D_AUDIO_STATE_EVT:
        if (param->audio_stat.state == ESP_A2D_AUDIO_STATE_STARTED) {
            s_bt_media_starting = false;
            s_bt_media_started = true;
            if (s_media_tmr) xTimerStop(s_media_tmr, 0);
            ESP_LOGI(TAG, "A2DP audio stream STARTED");
        } else {
            s_bt_media_starting = false;
            s_bt_media_started = false;
        }
        break;

    case ESP_A2D_MEDIA_CTRL_ACK_EVT:
        if (param->media_ctrl_stat.cmd == ESP_A2D_MEDIA_CTRL_CHECK_SRC_RDY) {
            if (param->media_ctrl_stat.status == ESP_A2D_MEDIA_CTRL_ACK_SUCCESS && s_bt_connected) {
                s_bt_media_starting = true;
                esp_a2d_media_ctrl(ESP_A2D_MEDIA_CTRL_START);
            } else {
                s_bt_media_starting = false;
            }
        } else if (param->media_ctrl_stat.cmd == ESP_A2D_MEDIA_CTRL_START) {
            s_bt_media_starting = false;
            if (param->media_ctrl_stat.status == ESP_A2D_MEDIA_CTRL_ACK_SUCCESS) {
                s_bt_media_started = true;
                if (s_media_tmr) xTimerStop(s_media_tmr, 0);
                ESP_LOGI(TAG, "A2DP media start ACK success");
            }
        }
        break;

    default:
        break;
    }
}

static void ensure_sync_primitives(void) {
    static portMUX_TYPE s_boot_mux = portMUX_INITIALIZER_UNLOCKED;
    if (s_init_lock && s_scan_lock && s_bt_ev) return;

    SemaphoreHandle_t il = xSemaphoreCreateMutex();
    SemaphoreHandle_t sl = xSemaphoreCreateMutex();
    EventGroupHandle_t ev = xEventGroupCreate();

    portENTER_CRITICAL(&s_boot_mux);
    if (!s_init_lock) { s_init_lock = il; il = NULL; }
    if (!s_scan_lock) { s_scan_lock = sl; sl = NULL; }
    if (!s_bt_ev)     { s_bt_ev = ev;     ev = NULL; }
    portEXIT_CRITICAL(&s_boot_mux);

    if (il) vSemaphoreDelete(il);
    if (sl) vSemaphoreDelete(sl);
    if (ev) vEventGroupDelete(ev);
}

int wroom_bt_ensure_init(void) {
    ensure_sync_primitives();
    if (!s_init_lock || !s_bt_ev) return -1;
    if (s_bt_inited) return 0;

    xSemaphoreTake(s_init_lock, portMAX_DELAY);
    if (s_bt_inited) {
        xSemaphoreGive(s_init_lock);
        return 0;
    }

    if (!wroom_radio_wait_transport(6000)) {
        ESP_LOGE(TAG, "ESP-Hosted SPI link to WROOM not ready");
        xSemaphoreGive(s_init_lock);
        return -2;
    }

    if (!s_pcm_ring) {
        s_pcm_ring = (uint8_t *)heap_caps_malloc(BT_PCM_CAP_BYTES, MALLOC_CAP_INTERNAL | MALLOC_CAP_8BIT);
        if (!s_pcm_ring) {
            s_pcm_ring = (uint8_t *)malloc(BT_PCM_CAP_BYTES);
        }
        if (!s_pcm_ring) {
            xSemaphoreGive(s_init_lock);
            return -3;
        }
    }
    wroom_bt_pcm_clear();

    if (!s_media_tmr) {
        s_media_tmr = xTimerCreate("bt_med", pdMS_TO_TICKS(600), pdTRUE, NULL, media_timer_cb);
    }

    esp_err_t err = esp_hosted_bt_controller_init();
    if (err != ESP_OK) {
        ESP_LOGW(TAG, "esp_hosted_bt_controller_init returned 0x%x (continuing)", (unsigned)err);
    }
    err = esp_hosted_bt_controller_enable();
    if (err != ESP_OK) {
        ESP_LOGW(TAG, "esp_hosted_bt_controller_enable returned 0x%x (continuing)", (unsigned)err);
    }

    hosted_hci_bluedroid_open();

    esp_bluedroid_hci_driver_operations_t hci_ops = {
        .send = hosted_hci_bluedroid_send,
        .check_send_available = hosted_hci_bluedroid_check_send_available,
        .register_host_callback = hosted_hci_bluedroid_register_host_callback,
    };
    err = esp_bluedroid_attach_hci_driver(&hci_ops);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "esp_bluedroid_attach_hci_driver failed: 0x%x", (unsigned)err);
        xSemaphoreGive(s_init_lock);
        return -4;
    }

    if (esp_bluedroid_get_status() == ESP_BLUEDROID_STATUS_UNINITIALIZED) {
        esp_bluedroid_config_t bd_cfg = BT_BLUEDROID_INIT_CONFIG_DEFAULT();
        err = esp_bluedroid_init_with_cfg(&bd_cfg);
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "esp_bluedroid_init_with_cfg failed: 0x%x", (unsigned)err);
            xSemaphoreGive(s_init_lock);
            return -5;
        }
    }

    if (esp_bluedroid_get_status() != ESP_BLUEDROID_STATUS_ENABLED) {
        err = esp_bluedroid_enable();
        if (err != ESP_OK) {
            ESP_LOGE(TAG, "esp_bluedroid_enable failed: 0x%x", (unsigned)err);
            xSemaphoreGive(s_init_lock);
            return -6;
        }
    }

    esp_bt_io_cap_t iocap = ESP_BT_IO_CAP_NONE;
    esp_bt_gap_set_security_param(ESP_BT_SP_IOCAP_MODE, &iocap, sizeof(uint8_t));
    esp_bt_pin_code_t pin_code = {0};
    esp_bt_gap_set_pin(ESP_BT_PIN_TYPE_VARIABLE, 0, pin_code);

    esp_bt_cod_t cod = {0};
    cod.major = ESP_BT_COD_MAJOR_DEV_AV;
    cod.minor = 0x0A;
    cod.service = ESP_BT_COD_SRVC_AUDIO | ESP_BT_COD_SRVC_CAPTURING;
    esp_bt_gap_set_cod(cod, ESP_BT_INIT_COD);

    esp_bt_gap_set_device_name(BT_DEVICE_NAME);
    esp_bt_gap_register_callback(bt_gap_cb);

    esp_avrc_ct_init();
    esp_avrc_ct_register_callback(bt_avrc_ct_cb);
    esp_avrc_tg_init();
    esp_avrc_tg_register_callback(bt_avrc_tg_cb);

    xEventGroupClearBits(s_bt_ev, BIT_BT_PROF_READY);
    esp_a2d_register_callback(bt_a2d_cb);
    esp_a2d_source_register_data_callback(bt_a2d_data_cb);
    err = esp_a2d_source_init();
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "esp_a2d_source_init failed: 0x%x", (unsigned)err);
        xSemaphoreGive(s_init_lock);
        return -7;
    }

    xEventGroupWaitBits(s_bt_ev, BIT_BT_PROF_READY, pdFALSE, pdTRUE, pdMS_TO_TICKS(3000));
    esp_bt_gap_set_scan_mode(ESP_BT_CONNECTABLE, ESP_BT_GENERAL_DISCOVERABLE);

    s_bt_inited = true;
    ESP_LOGI(TAG, "Bluedroid Classic A2DP Source ready over ESP-Hosted VHCI");
    xSemaphoreGive(s_init_lock);
    return 0;
}

bool wroom_bt_is_connected(void) {
    return s_bt_connected;
}

bool wroom_bt_is_streaming(void) {
    return s_bt_connected && s_bt_media_started;
}

void wroom_bt_get_status(char *out_buf, int buf_len) {
    if (!out_buf || buf_len <= 0) return;
    if (!s_bt_inited) {
        snprintf(out_buf, (size_t)buf_len, "BT: OFF (run 'bt scan' or 'bt')");
        return;
    }
    if (s_bt_connected) {
        const char *m = s_bt_media_started ? "A2DP READY" : "LINKED";
        snprintf(out_buf, (size_t)buf_len, "BT: %s [%s] (%s)",
                 s_peer_name[0] ? s_peer_name : "Headphones", s_peer_bda_str, m);
        return;
    }
    if (s_bt_connecting) {
        snprintf(out_buf, (size_t)buf_len, "BT: CONNECTING...");
        return;
    }
    if (s_bt_discovering) {
        snprintf(out_buf, (size_t)buf_len, "BT: SCANNING...");
        return;
    }
    const uint8_t *own = esp_bt_dev_get_address();
    if (own) {
        char own_str[18];
        format_bda(own, own_str);
        snprintf(out_buf, (size_t)buf_len, "BT: IDLE (%s [%s])", BT_DEVICE_NAME, own_str);
    } else {
        snprintf(out_buf, (size_t)buf_len, "BT: IDLE (%s)", BT_DEVICE_NAME);
    }
}

static int cmp_bt_entries(const void *a, const void *b) {
    const wroom_bt_entry_t *ea = (const wroom_bt_entry_t *)a;
    const wroom_bt_entry_t *eb = (const wroom_bt_entry_t *)b;
    if (ea->is_audio != eb->is_audio) {
        return (int)eb->is_audio - (int)ea->is_audio;
    }
    return (int)eb->rssi - (int)ea->rssi;
}

static void stop_discovery_sync(int wait_ms) {
    if (!s_bt_discovering) return;
    esp_bt_gap_cancel_discovery();
    if (s_bt_ev && wait_ms > 0) {
        xEventGroupWaitBits(s_bt_ev, BIT_BT_SCAN_DONE, pdFALSE, pdTRUE, pdMS_TO_TICKS(wait_ms));
    }
}

int wroom_bt_scan_devices(wroom_bt_entry_t *out_devs, int max_devs, int duration_1_28s) {
    int rc = wroom_bt_ensure_init();
    if (rc != 0) return rc;

    if (duration_1_28s < 2) duration_1_28s = 2;
    if (duration_1_28s > 12) duration_1_28s = 12;

    stop_discovery_sync(800);

    xSemaphoreTake(s_scan_lock, portMAX_DELAY);
    s_scan_count = 0;
    memset(s_scan_devs, 0, sizeof(s_scan_devs));
    xSemaphoreGive(s_scan_lock);

    xEventGroupClearBits(s_bt_ev, BIT_BT_SCAN_DONE);
    esp_err_t err = esp_bt_gap_start_discovery(ESP_BT_INQ_MODE_GENERAL_INQUIRY, (uint8_t)duration_1_28s, 0);
    if (err != ESP_OK) {
        ESP_LOGE(TAG, "esp_bt_gap_start_discovery failed: 0x%x", (unsigned)err);
        return -8;
    }

    int wait_ms = duration_1_28s * 1400 + 2000;
    xEventGroupWaitBits(s_bt_ev, BIT_BT_SCAN_DONE, pdFALSE, pdTRUE, pdMS_TO_TICKS(wait_ms));
    s_bt_discovering = false;

    // Resolve names for up to 3 unnamed audio devices (older headphones without EIR name)
    uint8_t unnamed_bdas[3][6];
    int unnamed_cnt = 0;
    xSemaphoreTake(s_scan_lock, portMAX_DELAY);
    for (int i = 0; i < s_scan_count && unnamed_cnt < 3; i++) {
        if (s_scan_devs[i].name[0] == '\0' && s_scan_devs[i].is_audio) {
            memcpy(unnamed_bdas[unnamed_cnt++], s_scan_devs[i].bda, 6);
        }
    }
    xSemaphoreGive(s_scan_lock);

    for (int i = 0; i < unnamed_cnt; i++) {
        xEventGroupClearBits(s_bt_ev, BIT_BT_RMT_NAME_DONE);
        if (esp_bt_gap_read_remote_name(unnamed_bdas[i]) == ESP_OK) {
            xEventGroupWaitBits(s_bt_ev, BIT_BT_RMT_NAME_DONE, pdFALSE, pdTRUE, pdMS_TO_TICKS(1200));
        }
    }

    int count = 0;
    xSemaphoreTake(s_scan_lock, portMAX_DELAY);
    if (s_scan_count > 1) {
        qsort(s_scan_devs, (size_t)s_scan_count, sizeof(wroom_bt_entry_t), cmp_bt_entries);
    }
    count = s_scan_count;
    if (out_devs && max_devs > 0) {
        int copy_n = count < max_devs ? count : max_devs;
        memcpy(out_devs, s_scan_devs, (size_t)copy_n * sizeof(wroom_bt_entry_t));
        count = copy_n;
    }
    xSemaphoreGive(s_scan_lock);

    return count;
}

int wroom_bt_disconnect_wait(int timeout_ms) {
    if (!s_bt_inited || !s_bt_connected) return 0;

    uint8_t target[6];
    memcpy(target, s_peer_bda, 6);
    xEventGroupClearBits(s_bt_ev, BIT_BT_DISCONNECTED);

    if (s_bt_media_started) {
        esp_a2d_media_ctrl(ESP_A2D_MEDIA_CTRL_SUSPEND);
        vTaskDelay(pdMS_TO_TICKS(60));
    }
    esp_err_t err = esp_a2d_source_disconnect(target);
    if (err != ESP_OK) return -1;

    if (timeout_ms > 0) {
        xEventGroupWaitBits(s_bt_ev, BIT_BT_DISCONNECTED, pdFALSE, pdTRUE, pdMS_TO_TICKS(timeout_ms));
    }
    return s_bt_connected ? -2 : 0;
}

int wroom_bt_connect_bda_wait(const uint8_t bda[6], const char *hint_name, int timeout_ms) {
    if (!bda) return -1;
    int rc = wroom_bt_ensure_init();
    if (rc != 0) return rc;

    stop_discovery_sync(1000);

    if (s_bt_connected) {
        if (memcmp(s_peer_bda, bda, 6) == 0) {
            return 1;
        }
        wroom_bt_disconnect_wait(3000);
    }

    memcpy(s_hint_bda, bda, 6);
    memset(s_hint_name, 0, sizeof(s_hint_name));
    if (hint_name && hint_name[0] != '\0') {
        strncpy(s_hint_name, hint_name, sizeof(s_hint_name) - 1);
    }

    uint8_t target[6];
    memcpy(target, bda, 6);

    xEventGroupClearBits(s_bt_ev, BIT_BT_CONNECTED | BIT_BT_CONN_FAIL);
    s_bt_connecting = true;
    esp_err_t err = esp_a2d_source_connect(target);
    if (err != ESP_OK) {
        s_bt_connecting = false;
        ESP_LOGE(TAG, "esp_a2d_source_connect failed: 0x%x", (unsigned)err);
        return -9;
    }

    if (timeout_ms <= 0) return 0;

    EventBits_t bits = xEventGroupWaitBits(
        s_bt_ev, BIT_BT_CONNECTED | BIT_BT_CONN_FAIL, pdFALSE, pdFALSE, pdMS_TO_TICKS(timeout_ms)
    );
    if (bits & BIT_BT_CONNECTED) return 1;
    if (bits & BIT_BT_CONN_FAIL) return -10;
    return 0;
}

bool wroom_bt_take_saved_device(char *out_bda, int bda_len, char *out_name, int name_len) {
    if (!s_bt_ev || !out_bda || bda_len <= 0 || !out_name || name_len <= 0) return false;
    EventBits_t bits = xEventGroupClearBits(s_bt_ev, BIT_BT_SAVE_DEV);
    if (!(bits & BIT_BT_SAVE_DEV)) return false;
    if (!s_bt_connected || s_peer_bda_str[0] == '\0') return false;
    snprintf(out_bda, (size_t)bda_len, "%s", s_peer_bda_str);
    snprintf(out_name, (size_t)name_len, "%s",
             s_peer_name[0] != '\0' ? s_peer_name : s_peer_bda_str);
    return true;
}

size_t wroom_bt_pcm_free_frames(void) {
    if (!s_pcm_ring) return 0;
    portENTER_CRITICAL(&s_pcm_mux);
    size_t free_bytes = BT_PCM_CAP_BYTES - s_pcm_used;
    portEXIT_CRITICAL(&s_pcm_mux);
    return free_bytes / 4U;
}

void wroom_bt_pcm_clear(void) {
    if (!s_pcm_ring) return;
    portENTER_CRITICAL(&s_pcm_mux);
    s_pcm_r = 0;
    s_pcm_w = 0;
    s_pcm_used = 0;
    portEXIT_CRITICAL(&s_pcm_mux);
}

size_t wroom_bt_pcm_write(const int16_t *stereo_44k1, size_t frames) {
    if (!stereo_44k1 || frames == 0 || !s_pcm_ring || !s_bt_connected) return 0;

    if (!s_bt_media_started && !s_bt_media_starting && s_media_tmr) {
        if (!xTimerIsTimerActive(s_media_tmr)) {
            xTimerStart(s_media_tmr, 0);
        }
    }

    const uint8_t *src = (const uint8_t *)stereo_44k1;
    size_t bytes = frames * 4U;
    size_t written = 0;

    portENTER_CRITICAL(&s_pcm_mux);
    size_t free_bytes = (BT_PCM_CAP_BYTES - s_pcm_used) & ~3U;
    size_t put = bytes < free_bytes ? bytes : free_bytes;
    if (put > 0) {
        size_t first = BT_PCM_CAP_BYTES - s_pcm_w;
        if (first > put) first = put;
        memcpy(s_pcm_ring + s_pcm_w, src, first);
        if (put > first) {
            memcpy(s_pcm_ring, src + first, put - first);
        }
        s_pcm_w = (s_pcm_w + put) % BT_PCM_CAP_BYTES;
        s_pcm_used += put;
        written = put;
    }
    portEXIT_CRITICAL(&s_pcm_mux);

    return written / 4U;
}
