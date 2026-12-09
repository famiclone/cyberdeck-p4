#include "wroom_radio.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "freertos/event_groups.h"
#include "esp_log.h"
#include "esp_event.h"
#include "esp_netif.h"
#ifndef CONFIG_WIFI_RMT_ESPNOW_MAX_ENCRYPT_NUM
#define CONFIG_WIFI_RMT_ESPNOW_MAX_ENCRYPT_NUM 7
#endif
#include "esp_wifi.h"
#include "nvs_flash.h"
#include "driver/gpio.h"
#include "esp_hosted.h"

static const char *TAG = "WROOM_RADIO";

#define BIT_TRANSPORT_UP BIT0
#define BIT_WIFI_READY   BIT1
#define BIT_GOT_IP       BIT2
#define BIT_CONN_FAIL    BIT3
#define BIT_SAVE_CREDS   BIT4

static EventGroupHandle_t s_ev;
static char s_status[64] = "WROOM: BOOTING...";
static char s_ip[20] = "";
static char s_cur_ssid[33] = "";
static char s_cur_pass[65] = "";
static volatile bool s_connecting = false;
static volatile bool s_should_save_on_ip = false;
static volatile int s_retry_left = 0;
static uint32_t s_fw_major = 0, s_fw_minor = 0, s_fw_patch = 0;

static void hosted_event_handler(void *arg, esp_event_base_t base, int32_t id, void *data) {
    if (base == ESP_HOSTED_EVENT) {
        if (id == ESP_HOSTED_EVENT_TRANSPORT_UP) {
            ESP_LOGI(TAG, "ESP-Hosted SPI transport UP!");
            xEventGroupSetBits(s_ev, BIT_TRANSPORT_UP);
        } else if (id == ESP_HOSTED_EVENT_CP_INIT) {
            ESP_LOGI(TAG, "ESP32-WROOM sent CP_INIT event");
        } else if (id == ESP_HOSTED_EVENT_TRANSPORT_DOWN || id == ESP_HOSTED_EVENT_TRANSPORT_FAILURE) {
            ESP_LOGW(TAG, "ESP-Hosted transport down/failure (id=%ld)", (long)id);
            snprintf(s_status, sizeof(s_status), "WROOM: LINK LOST");
        }
    } else if (base == WIFI_EVENT) {
        if (id == WIFI_EVENT_STA_DISCONNECTED) {
            xEventGroupClearBits(s_ev, BIT_GOT_IP);
            s_ip[0] = '\0';
            if (s_connecting) {
                if (s_retry_left > 0) {
                    s_retry_left--;
                    esp_wifi_connect();
                } else {
                    s_connecting = false;
                    s_should_save_on_ip = false;
                    xEventGroupSetBits(s_ev, BIT_CONN_FAIL);
                }
            }
            if (!s_connecting && (xEventGroupGetBits(s_ev) & BIT_WIFI_READY)) {
                snprintf(s_status, sizeof(s_status), "WROOM: v%lu.%lu.%lu WIFI IDLE",
                         (unsigned long)s_fw_major, (unsigned long)s_fw_minor, (unsigned long)s_fw_patch);
            }
        }
    } else if (base == IP_EVENT && id == IP_EVENT_STA_GOT_IP) {
        ip_event_got_ip_t *ev = (ip_event_got_ip_t *)data;
        snprintf(s_ip, sizeof(s_ip), IPSTR, IP2STR(&ev->ip_info.ip));
        snprintf(s_status, sizeof(s_status), "WEB SD: http://%s", s_ip);
        s_connecting = false;
        if (s_should_save_on_ip && s_cur_ssid[0] != '\0') {
            s_should_save_on_ip = false;
            xEventGroupSetBits(s_ev, BIT_SAVE_CREDS);
        }
        xEventGroupSetBits(s_ev, BIT_GOT_IP);
        ESP_LOGI(TAG, "Got IP: %s (starting SD web file manager)", s_ip);
        sdcard_httpd_start();
    }
}

static void wroom_init_task(void *arg) {
    snprintf(s_status, sizeof(s_status), "WROOM: SPI LINKING...");
    ESP_LOGI(TAG, "Starting esp_hosted_init()...");

    if (esp_hosted_init() != ESP_OK) {
        snprintf(s_status, sizeof(s_status), "WROOM: HOSTED INIT ERR");
        vTaskDelete(NULL);
        return;
    }
    esp_hosted_connect_to_slave();

    EventBits_t bits = xEventGroupWaitBits(
        s_ev, BIT_TRANSPORT_UP, pdFALSE, pdTRUE, pdMS_TO_TICKS(7000)
    );
    if (!(bits & BIT_TRANSPORT_UP)) {
        int hs = gpio_get_level(18);
        int dr = gpio_get_level(19);
        ESP_LOGE(TAG, "WROOM SPI timeout! HS(18)=%d DR(19)=%d", hs, dr);
        snprintf(s_status, sizeof(s_status), "WROOM TIMEOUT HS:%d DR:%d", hs, dr);
        vTaskDelete(NULL);
        return;
    }

    esp_hosted_coprocessor_fwver_t ver = {0};
    if (esp_hosted_get_coprocessor_fwversion(&ver) == ESP_OK) {
        s_fw_major = ver.major1;
        s_fw_minor = ver.minor1;
        s_fw_patch = ver.patch1;
    }

    esp_netif_create_default_wifi_sta();
    wifi_init_config_t cfg = WIFI_INIT_CONFIG_DEFAULT();
    esp_err_t err = esp_wifi_init(&cfg);
    if (err == ESP_OK) {
        err = esp_wifi_set_mode(WIFI_MODE_STA);
    }
    if (err == ESP_OK) {
        err = esp_wifi_start();
    }

    if (err == ESP_OK) {
        xEventGroupSetBits(s_ev, BIT_WIFI_READY);
        snprintf(s_status, sizeof(s_status), "WROOM: OK v%lu.%lu.%lu READY",
                 (unsigned long)s_fw_major, (unsigned long)s_fw_minor, (unsigned long)s_fw_patch);
        ESP_LOGI(TAG, "WROOM Wi-Fi STA ready (FW v%lu.%lu.%lu)",
                 (unsigned long)s_fw_major, (unsigned long)s_fw_minor, (unsigned long)s_fw_patch);
    } else {
        snprintf(s_status, sizeof(s_status), "WROOM: WIFI ERR 0x%X", (unsigned)err);
        ESP_LOGE(TAG, "esp_wifi start failed: 0x%x", (unsigned)err);
    }

    vTaskDelete(NULL);
}

int wroom_radio_start(void) {
    s_ev = xEventGroupCreate();
    if (!s_ev) return -1;

    esp_err_t ret = nvs_flash_init();
    if (ret == ESP_ERR_NVS_NO_FREE_PAGES || ret == ESP_ERR_NVS_NEW_VERSION_FOUND) {
        nvs_flash_erase();
        ret = nvs_flash_init();
    }
    if (ret != ESP_OK) return (int)ret;

    ret = esp_netif_init();
    if (ret != ESP_OK && ret != ESP_ERR_INVALID_STATE) return (int)ret;

    ret = esp_event_loop_create_default();
    if (ret != ESP_OK && ret != ESP_ERR_INVALID_STATE) return (int)ret;

    esp_event_handler_register(ESP_HOSTED_EVENT, ESP_EVENT_ANY_ID, &hosted_event_handler, NULL);
    esp_event_handler_register(WIFI_EVENT, ESP_EVENT_ANY_ID, &hosted_event_handler, NULL);
    esp_event_handler_register(IP_EVENT, IP_EVENT_STA_GOT_IP, &hosted_event_handler, NULL);

    xTaskCreate(wroom_init_task, "wroom_init", 6144, NULL, 5, NULL);
    return 0;
}

bool wroom_radio_is_ready(void) {
    if (!s_ev) return false;
    return (xEventGroupGetBits(s_ev) & BIT_WIFI_READY) != 0;
}

bool wroom_radio_wait_transport(int timeout_ms) {
    if (!s_ev) return false;
    if (xEventGroupGetBits(s_ev) & BIT_TRANSPORT_UP) return true;
    if (timeout_ms <= 0) return false;
    EventBits_t bits = xEventGroupWaitBits(
        s_ev, BIT_TRANSPORT_UP, pdFALSE, pdTRUE, pdMS_TO_TICKS(timeout_ms)
    );
    return (bits & BIT_TRANSPORT_UP) != 0;
}

void wroom_radio_get_status(char *out_buf, int buf_len) {
    if (!out_buf || buf_len <= 0) return;
    snprintf(out_buf, (size_t)buf_len, "%s", s_status);
}

void wroom_radio_get_ip(char *out_buf, int buf_len) {
    if (!out_buf || buf_len <= 0) return;
    snprintf(out_buf, (size_t)buf_len, "%s", s_ip);
}

int wroom_radio_scan(char *out_buf, int buf_len) {
    if (!out_buf || buf_len <= 0) return -1;
    if (!wroom_radio_is_ready()) {
        int hs = gpio_get_level(18);
        int dr = gpio_get_level(19);
        snprintf(out_buf, (size_t)buf_len, "WROOM not ready (%s, HS=%d DR=%d)", s_status, hs, dr);
        return -1;
    }

    wifi_scan_config_t scan_cfg = {
        .show_hidden = false,
        .scan_type = WIFI_SCAN_TYPE_ACTIVE,
    };
    esp_err_t err = esp_wifi_scan_start(&scan_cfg, true);
    if (err != ESP_OK) {
        snprintf(out_buf, (size_t)buf_len, "Scan err: 0x%X", (unsigned)err);
        return (int)err;
    }

    uint16_t ap_num = 0;
    esp_wifi_scan_get_ap_num(&ap_num);
    uint16_t max_aps = ap_num < 7 ? ap_num : 7;
    wifi_ap_record_t aps[7];
    memset(aps, 0, sizeof(aps));
    if (max_aps > 0) {
        esp_wifi_scan_get_ap_records(&max_aps, aps);
    }

    int pos = snprintf(out_buf, (size_t)buf_len, "APs found: %u", (unsigned)ap_num);
    for (uint16_t i = 0; i < max_aps && pos < buf_len - 4; i++) {
        pos += snprintf(out_buf + pos, (size_t)(buf_len - pos),
                        "\n%u) %.24s (%ddBm)",
                        (unsigned)(i + 1), (const char *)aps[i].ssid, (int)aps[i].rssi);
    }
    return (int)ap_num;
}

static bool wroom_wait_ready(int timeout_ms) {
    if (!s_ev) return false;
    if (xEventGroupGetBits(s_ev) & BIT_WIFI_READY) return true;
    if (timeout_ms <= 0) return false;
    EventBits_t bits = xEventGroupWaitBits(
        s_ev, BIT_WIFI_READY, pdFALSE, pdTRUE, pdMS_TO_TICKS(timeout_ms)
    );
    return (bits & BIT_WIFI_READY) != 0;
}

int wroom_radio_scan_aps(wroom_ap_entry_t *out_aps, int max_aps) {
    if (!wroom_wait_ready(5000)) return -1;

    if (s_connecting) {
        s_connecting = false;
        s_should_save_on_ip = false;
        esp_wifi_disconnect();
        vTaskDelay(pdMS_TO_TICKS(60));
    }

    wifi_scan_config_t scan_cfg = {
        .show_hidden = false,
        .scan_type = WIFI_SCAN_TYPE_ACTIVE,
    };
    esp_err_t err = esp_wifi_scan_start(&scan_cfg, true);
    if (err == ESP_ERR_WIFI_STATE) {
        esp_wifi_disconnect();
        vTaskDelay(pdMS_TO_TICKS(60));
        err = esp_wifi_scan_start(&scan_cfg, true);
    }
    if (err != ESP_OK) return -2;

    uint16_t ap_num = 0;
    esp_wifi_scan_get_ap_num(&ap_num);
    if (ap_num == 0 || !out_aps || max_aps <= 0) {
        if (ap_num > 0) {
            uint16_t zero = 0;
            esp_wifi_scan_get_ap_records(&zero, NULL);
        }
        return 0;
    }

    uint16_t fetch = ap_num < (uint16_t)max_aps ? ap_num : (uint16_t)max_aps;
    wifi_ap_record_t *recs = (wifi_ap_record_t *)calloc(fetch, sizeof(wifi_ap_record_t));
    if (!recs) return -3;

    if (esp_wifi_scan_get_ap_records(&fetch, recs) != ESP_OK) {
        free(recs);
        return -2;
    }

    for (uint16_t i = 0; i < fetch; i++) {
        memset(out_aps[i].ssid, 0, sizeof(out_aps[i].ssid));
        memcpy(out_aps[i].ssid, recs[i].ssid, 32);
        out_aps[i].ssid[32] = '\0';
        out_aps[i].rssi = recs[i].rssi;
    }
    free(recs);
    return (int)fetch;
}

int wroom_radio_connect(const char *ssid, const char *password) {
    if (!ssid || ssid[0] == '\0') return -1;
    if (!wroom_wait_ready(5000)) return -1;

    wifi_config_t wifi_cfg = {0};
    strncpy((char *)wifi_cfg.sta.ssid, ssid, sizeof(wifi_cfg.sta.ssid) - 1);
    if (password && password[0] != '\0') {
        strncpy((char *)wifi_cfg.sta.password, password, sizeof(wifi_cfg.sta.password) - 1);
    }

    s_connecting = false;
    s_should_save_on_ip = false;
    esp_wifi_disconnect();
    vTaskDelay(pdMS_TO_TICKS(60));

    esp_err_t err = esp_wifi_set_config(WIFI_IF_STA, &wifi_cfg);
    if (err != ESP_OK) return (int)err;

    memset(s_cur_ssid, 0, sizeof(s_cur_ssid));
    memset(s_cur_pass, 0, sizeof(s_cur_pass));
    strncpy(s_cur_ssid, ssid, sizeof(s_cur_ssid) - 1);
    if (password) {
        strncpy(s_cur_pass, password, sizeof(s_cur_pass) - 1);
    }

    xEventGroupClearBits(s_ev, BIT_GOT_IP | BIT_CONN_FAIL | BIT_SAVE_CREDS);
    s_retry_left = 1;
    s_should_save_on_ip = true;
    s_connecting = true;

    snprintf(s_status, sizeof(s_status), "WIFI: CONNECTING...");
    err = esp_wifi_connect();
    if (err != ESP_OK) {
        s_connecting = false;
        s_should_save_on_ip = false;
        return (int)err;
    }
    return 0;
}

int wroom_radio_connect_wait(const char *ssid, const char *password, int timeout_ms) {
    int rc = wroom_radio_connect(ssid, password);
    if (rc != 0) return rc < 0 ? rc : -3;
    if (timeout_ms <= 0) return 0;

    EventBits_t bits = xEventGroupWaitBits(
        s_ev, BIT_GOT_IP | BIT_CONN_FAIL, pdFALSE, pdFALSE, pdMS_TO_TICKS(timeout_ms)
    );
    if (bits & BIT_GOT_IP) return 1;
    if (bits & BIT_CONN_FAIL) return -2;
    return 0;
}

bool wroom_radio_take_saved_creds(char *out_ssid, int ssid_len, char *out_pass, int pass_len) {
    if (!s_ev || !out_ssid || ssid_len <= 0 || !out_pass || pass_len <= 0) return false;
    EventBits_t bits = xEventGroupClearBits(s_ev, BIT_SAVE_CREDS);
    if (!(bits & BIT_SAVE_CREDS)) return false;
    if (s_cur_ssid[0] == '\0') return false;
    snprintf(out_ssid, (size_t)ssid_len, "%s", s_cur_ssid);
    snprintf(out_pass, (size_t)pass_len, "%s", s_cur_pass);
    return true;
}
