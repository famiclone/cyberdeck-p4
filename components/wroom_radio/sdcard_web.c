#include "wroom_radio.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <strings.h>
#include <dirent.h>
#include <sys/stat.h>
#include <unistd.h>
#include <errno.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "esp_log.h"
#include "esp_vfs_fat.h"
#include "esp_heap_caps.h"
#include "driver/gpio.h"
#include "driver/sdmmc_host.h"
#include "sdmmc_cmd.h"
#include "esp_http_server.h"
#include "soc/soc_caps.h"

#if SOC_SDMMC_IO_POWER_EXTERNAL
#include "sd_pwr_ctrl_by_on_chip_ldo.h"
#endif

static const char *TAG = "SDCARD_WEB";

#define SD_MOUNT_POINT "/sdcard"
#define PIN_SD_CLK     43
#define PIN_SD_CMD     44
#define PIN_SD_D0      39
#define PIN_SD_D1      40
#define PIN_SD_D2      41
#define PIN_SD_D3      42
#define PIN_SD_PWR     45

static sdmmc_card_t *s_card = NULL;
#if SOC_SDMMC_IO_POWER_EXTERNAL
static sd_pwr_ctrl_handle_t s_ldo_hdl = NULL;
#endif
static httpd_handle_t s_httpd = NULL;
static volatile bool s_web_ui_dirty = false;

bool sdcard_web_take_dirty(void) {
    if (s_web_ui_dirty) {
        s_web_ui_dirty = false;
        return true;
    }
    return false;
}

static void mark_dirty_if_relevant(const char *full_path) {
    if (!full_path) return;
    if (strstr(full_path, "/user/config.ini") != NULL ||
        strstr(full_path, "/user/aliases.ini") != NULL ||
        strstr(full_path, "/user/icons/") != NULL ||
        strstr(full_path, "/user/fonts/") != NULL ||
        strstr(full_path, "/user/.config/") != NULL ||
        strstr(full_path, "/img/") != NULL) {
        s_web_ui_dirty = true;
    }
}

static void *web_buf_alloc(size_t sz) {
    void *p = heap_caps_malloc(sz, MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT);
    if (!p) {
        p = malloc(sz);
    }
    return p;
}

static void sd_power_on_slot(void) {
    gpio_config_t io_conf = {
        .pin_bit_mask = (1ULL << PIN_SD_PWR),
        .mode = GPIO_MODE_OUTPUT,
        .pull_up_en = GPIO_PULLUP_DISABLE,
        .pull_down_en = GPIO_PULLDOWN_DISABLE,
        .intr_type = GPIO_INTR_DISABLE,
    };
    gpio_config(&io_conf);
    gpio_set_level(PIN_SD_PWR, 1);
    vTaskDelay(pdMS_TO_TICKS(40));
    gpio_set_level(PIN_SD_PWR, 0);
    vTaskDelay(pdMS_TO_TICKS(40));
}

static void format_card_summary(char *out_info, int buf_len) {
    if (!out_info || buf_len <= 0) return;
    if (!s_card) {
        snprintf(out_info, (size_t)buf_len, "SD: NOT MOUNTED");
        return;
    }
    uint64_t cap_mb = ((uint64_t)s_card->csd.capacity * (uint64_t)s_card->csd.sector_size) / (1024ULL * 1024ULL);
    snprintf(out_info, (size_t)buf_len, "SD OK: %s (%llu MB)", s_card->cid.name, (unsigned long long)cap_mb);
}

bool sdcard_is_mounted(void) {
    return s_card != NULL;
}

static void ensure_base_dirs(void) {
    if (!sdcard_is_mounted()) return;
    mkdir("/sdcard/apps", 0775);
    mkdir("/sdcard/img", 0775);
    mkdir("/sdcard/user", 0775);
    mkdir("/sdcard/user/icons", 0775);
    mkdir("/sdcard/user/.config", 0775);
}

int sdcard_mount(char *out_info, int buf_len) {
    if (s_card != NULL) {
        format_card_summary(out_info, buf_len);
        return 0;
    }

    sd_power_on_slot();

    sdmmc_host_t host = SDMMC_HOST_DEFAULT();
    host.slot = SDMMC_HOST_SLOT_0;
    host.max_freq_khz = SDMMC_FREQ_DEFAULT;

#if SOC_SDMMC_IO_POWER_EXTERNAL
    if (s_ldo_hdl == NULL) {
        sd_pwr_ctrl_ldo_config_t ldo_cfg = {
            .ldo_chan_id = 4,
        };
        esp_err_t ldo_err = sd_pwr_ctrl_new_on_chip_ldo(&ldo_cfg, &s_ldo_hdl);
        if (ldo_err != ESP_OK) {
            ESP_LOGW(TAG, "LDO ch4 init returned 0x%x", (unsigned)ldo_err);
        }
    }
    if (s_ldo_hdl != NULL) {
        host.pwr_ctrl_handle = s_ldo_hdl;
    }
#endif

    sdmmc_slot_config_t slot_cfg = SDMMC_SLOT_CONFIG_DEFAULT();
    slot_cfg.width = 4;
    slot_cfg.clk = PIN_SD_CLK;
    slot_cfg.cmd = PIN_SD_CMD;
    slot_cfg.d0 = PIN_SD_D0;
    slot_cfg.d1 = PIN_SD_D1;
    slot_cfg.d2 = PIN_SD_D2;
    slot_cfg.d3 = PIN_SD_D3;
    slot_cfg.flags |= SDMMC_SLOT_FLAG_INTERNAL_PULLUP;

    esp_vfs_fat_sdmmc_mount_config_t mount_cfg = {
        .format_if_mount_failed = false,
        .max_files = 10,
        .allocation_unit_size = 16 * 1024,
    };

    esp_err_t ret = esp_vfs_fat_sdmmc_mount(SD_MOUNT_POINT, &host, &slot_cfg, &mount_cfg, &s_card);
    if (ret != ESP_OK) {
        s_card = NULL;
        if (out_info && buf_len > 0) {
            snprintf(out_info, (size_t)buf_len, "SD ERR: %s (0x%X)", esp_err_to_name(ret), (unsigned)ret);
        }
        ESP_LOGW(TAG, "SD mount failed: %s (0x%x)", esp_err_to_name(ret), (unsigned)ret);
        return (int)ret;
    }

    ensure_base_dirs();
    format_card_summary(out_info, buf_len);
    ESP_LOGI(TAG, "%s", out_info ? out_info : "SD mounted");
    return 0;
}

int sdcard_unmount(void) {
    if (!s_card) return 0;
    esp_err_t ret = esp_vfs_fat_sdcard_unmount(SD_MOUNT_POINT, s_card);
    s_card = NULL;
    return (int)ret;
}

static int hex_val(char c) {
    if (c >= '0' && c <= '9') return c - '0';
    if (c >= 'a' && c <= 'f') return c - 'a' + 10;
    if (c >= 'A' && c <= 'F') return c - 'A' + 10;
    return -1;
}

static void url_decode(char *dst, size_t dst_len, const char *src) {
    size_t di = 0;
    for (size_t si = 0; src[si] != '\0' && di + 1 < dst_len; si++) {
        if (src[si] == '%' && src[si + 1] && src[si + 2]) {
            int hi = hex_val(src[si + 1]);
            int lo = hex_val(src[si + 2]);
            if (hi >= 0 && lo >= 0) {
                dst[di++] = (char)((hi << 4) | lo);
                si += 2;
                continue;
            }
        } else if (src[si] == '+') {
            dst[di++] = ' ';
            continue;
        }
        dst[di++] = src[si];
    }
    dst[di] = '\0';
}

static bool has_dotdot_segment(const char *p) {
    const char *cur = p;
    while (*cur) {
        while (*cur == '/') cur++;
        const char *start = cur;
        while (*cur && *cur != '/') cur++;
        size_t len = (size_t)(cur - start);
        if (len == 2 && start[0] == '.' && start[1] == '.') {
            return true;
        }
        if (len == 1 && start[0] == '.') {
            return true;
        }
    }
    return false;
}

static bool sanitize_rel_path(const char *raw, char *full_path, size_t full_len, bool allow_root) {
    if (!raw || !full_path || full_len < 16) return false;
    while (*raw == '/') raw++;
    if (strncmp(raw, "sdcard/", 7) == 0) {
        raw += 7;
    } else if (strcmp(raw, "sdcard") == 0) {
        raw += 6;
    }
    while (*raw == '/') raw++;

    if (*raw == '\0') {
        if (!allow_root) return false;
        snprintf(full_path, full_len, "%s", SD_MOUNT_POINT);
        return true;
    }
    if (has_dotdot_segment(raw)) {
        return false;
    }
    char clean[256];
    snprintf(clean, sizeof(clean), "%s", raw);
    size_t clen = strlen(clean);
    while (clen > 0 && clean[clen - 1] == '/') {
        clean[--clen] = '\0';
    }
    if (clen == 0) {
        if (!allow_root) return false;
        snprintf(full_path, full_len, "%s", SD_MOUNT_POINT);
        return true;
    }
    int n = snprintf(full_path, full_len, "%s/%s", SD_MOUNT_POINT, clean);
    return n > 0 && (size_t)n < full_len;
}

static bool extract_query_path(httpd_req_t *req, const char *key, char *full_path, size_t full_len, bool allow_root) {
    char query[512];
    char raw_val[256];
    char decoded[256];
    if (httpd_req_get_url_query_str(req, query, sizeof(query)) != ESP_OK) {
        if (allow_root) {
            snprintf(full_path, full_len, "%s", SD_MOUNT_POINT);
            return true;
        }
        return false;
    }
    if (httpd_query_key_value(query, key, raw_val, sizeof(raw_val)) != ESP_OK) {
        if (allow_root) {
            snprintf(full_path, full_len, "%s", SD_MOUNT_POINT);
            return true;
        }
        return false;
    }
    url_decode(decoded, sizeof(decoded), raw_val);
    return sanitize_rel_path(decoded, full_path, full_len, allow_root);
}

static void mkdir_p(const char *dir_path) {
    char tmp[288];
    snprintf(tmp, sizeof(tmp), "%s", dir_path);
    size_t len = strlen(tmp);
    size_t root_len = strlen(SD_MOUNT_POINT);
    if (len <= root_len) return;
    for (size_t i = root_len + 1; i < len; i++) {
        if (tmp[i] == '/') {
            tmp[i] = '\0';
            mkdir(tmp, 0775);
            tmp[i] = '/';
        }
    }
    mkdir(tmp, 0775);
}

static void ensure_parent_dirs(const char *full_path) {
    char tmp[288];
    snprintf(tmp, sizeof(tmp), "%s", full_path);
    char *slash = strrchr(tmp, '/');
    if (slash && (size_t)(slash - tmp) > strlen(SD_MOUNT_POINT)) {
        *slash = '\0';
        mkdir_p(tmp);
    }
}

static int rm_recursive(const char *path, int depth) {
    if (depth > 8 || strcmp(path, SD_MOUNT_POINT) == 0) return -1;
    struct stat st;
    if (stat(path, &st) != 0) return -1;
    if (!S_ISDIR(st.st_mode)) {
        return unlink(path);
    }
    DIR *dir = opendir(path);
    if (!dir) return -1;
    struct dirent *ent;
    char child[320];
    while ((ent = readdir(dir)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        int n = snprintf(child, sizeof(child), "%s/%s", path, ent->d_name);
        if (n > 0 && (size_t)n < sizeof(child)) {
            rm_recursive(child, depth + 1);
        }
    }
    closedir(dir);
    return rmdir(path);
}

static int copy_file_fallback(const char *src, const char *dst) {
    FILE *in = fopen(src, "rb");
    if (!in) return -1;
    FILE *out = fopen(dst, "wb");
    if (!out) {
        fclose(in);
        return -1;
    }
    char *buf = (char *)web_buf_alloc(8192);
    if (!buf) {
        fclose(in);
        fclose(out);
        return -1;
    }
    int rc = 0;
    size_t n;
    while ((n = fread(buf, 1, 8192, in)) > 0) {
        if (fwrite(buf, 1, n, out) != n) {
            rc = -1;
            break;
        }
    }
    free(buf);
    fclose(in);
    fclose(out);
    if (rc == 0) {
        unlink(src);
    } else {
        unlink(dst);
    }
    return rc;
}

static int move_path(const char *src, const char *dst) {
    if (strcmp(src, dst) == 0) return 0;
    struct stat st_src;
    if (stat(src, &st_src) != 0) return -1;
    ensure_parent_dirs(dst);

    struct stat st_dst;
    if (stat(dst, &st_dst) == 0 && !S_ISDIR(st_dst.st_mode) && !S_ISDIR(st_src.st_mode)) {
        unlink(dst);
    }
    if (rename(src, dst) == 0) {
        return 0;
    }
    if (!S_ISDIR(st_src.st_mode)) {
        return copy_file_fallback(src, dst);
    }
    return -1;
}

static void json_escape(const char *in, char *out, size_t out_len) {
    size_t oi = 0;
    for (size_t i = 0; in[i] != '\0' && oi + 6 < out_len; i++) {
        unsigned char c = (unsigned char)in[i];
        if (c == '"' || c == '\\') {
            out[oi++] = '\\';
            out[oi++] = (char)c;
        } else if (c == '\n') {
            out[oi++] = '\\';
            out[oi++] = 'n';
        } else if (c == '\r') {
            out[oi++] = '\\';
            out[oi++] = 'r';
        } else if (c == '\t') {
            out[oi++] = '\\';
            out[oi++] = 't';
        } else if (c >= 0x20) {
            out[oi++] = (char)c;
        }
    }
    out[oi] = '\0';
}

static const char *guess_mime_type(const char *path) {
    const char *dot = strrchr(path, '.');
    if (!dot) return "application/octet-stream";
    if (strcasecmp(dot, ".bmp") == 0) return "image/bmp";
    if (strcasecmp(dot, ".png") == 0) return "image/png";
    if (strcasecmp(dot, ".jpg") == 0 || strcasecmp(dot, ".jpeg") == 0) return "image/jpeg";
    if (strcasecmp(dot, ".gif") == 0) return "image/gif";
    if (strcasecmp(dot, ".webp") == 0) return "image/webp";
    if (strcasecmp(dot, ".svg") == 0) return "image/svg+xml";
    if (strcasecmp(dot, ".ini") == 0 || strcasecmp(dot, ".txt") == 0 ||
        strcasecmp(dot, ".cfg") == 0 || strcasecmp(dot, ".ico") == 0 ||
        strcasecmp(dot, ".md") == 0  || strcasecmp(dot, ".json") == 0 ||
        strcasecmp(dot, ".csv") == 0 || strcasecmp(dot, ".log") == 0 ||
        strcasecmp(dot, ".sh") == 0  || strcasecmp(dot, ".rs") == 0 ||
        strcasecmp(dot, ".c") == 0   || strcasecmp(dot, ".h") == 0 ||
        strcasecmp(dot, ".toml") == 0) {
        return "text/plain; charset=utf-8";
    }
    return "application/octet-stream";
}

// ------------------------- REST API Handlers -------------------------

static esp_err_t handle_api_status(httpd_req_t *req) {
    char card_info[64];
    if (!sdcard_is_mounted()) {
        sdcard_mount(card_info, sizeof(card_info));
    } else {
        format_card_summary(card_info, sizeof(card_info));
    }
    ensure_base_dirs();

    uint64_t total_b = 0, free_b = 0;
    if (sdcard_is_mounted()) {
        esp_vfs_fat_info(SD_MOUNT_POINT, &total_b, &free_b);
    }
    size_t sram_free = heap_caps_get_free_size(MALLOC_CAP_INTERNAL);
    size_t psram_free = heap_caps_get_free_size(MALLOC_CAP_SPIRAM);
    size_t psram_largest = heap_caps_get_largest_free_block(MALLOC_CAP_SPIRAM);

    char esc_card[96];
    json_escape(card_info, esc_card, sizeof(esc_card));

    char json[384];
    snprintf(
        json,
        sizeof(json),
        "{\"mounted\":%s,\"card\":\"%s\",\"sd_total_mb\":%llu,\"sd_free_mb\":%llu,"
        "\"sram_free_kb\":%u,\"psram_free_kb\":%u,\"psram_max_kb\":%u}",
        sdcard_is_mounted() ? "true" : "false",
        esc_card,
        (unsigned long long)(total_b / (1024ULL * 1024ULL)),
        (unsigned long long)(free_b / (1024ULL * 1024ULL)),
        (unsigned)(sram_free / 1024),
        (unsigned)(psram_free / 1024),
        (unsigned)(psram_largest / 1024)
    );

    httpd_resp_set_type(req, "application/json; charset=utf-8");
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");
    return httpd_resp_sendstr(req, json);
}

static esp_err_t handle_api_ls(httpd_req_t *req) {
    if (!sdcard_is_mounted()) {
        char info[64];
        sdcard_mount(info, sizeof(info));
    }
    ensure_base_dirs();

    char dir_path[288];
    if (!sdcard_is_mounted() || !extract_query_path(req, "d", dir_path, sizeof(dir_path), true)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Bad dir");
    }

    httpd_resp_set_type(req, "application/json; charset=utf-8");
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");

    DIR *dir = opendir(dir_path);
    if (!dir) {
        return httpd_resp_sendstr(req, "[]");
    }

    httpd_resp_sendstr_chunk(req, "[");
    bool first = true;
    struct dirent *ent;
    char fpath[352];
    char esc_name[256];
    char item[384];

    while ((ent = readdir(dir)) != NULL) {
        if (strcmp(ent->d_name, ".") == 0 || strcmp(ent->d_name, "..") == 0) continue;
        int n = snprintf(fpath, sizeof(fpath), "%s/%s", dir_path, ent->d_name);
        if (n <= 0 || (size_t)n >= sizeof(fpath)) continue;

        struct stat st;
        bool is_dir = (ent->d_type == DT_DIR);
        unsigned long long sz = 0;
        if (stat(fpath, &st) == 0) {
            is_dir = S_ISDIR(st.st_mode);
            sz = is_dir ? 0ULL : (unsigned long long)st.st_size;
        }
        json_escape(ent->d_name, esc_name, sizeof(esc_name));
        snprintf(
            item,
            sizeof(item),
            "%s{\"name\":\"%s\",\"dir\":%s,\"size\":%llu}",
            first ? "" : ",",
            esc_name,
            is_dir ? "true" : "false",
            sz
        );
        first = false;
        if (httpd_resp_sendstr_chunk(req, item) != ESP_OK) {
            break;
        }
    }
    closedir(dir);
    httpd_resp_sendstr_chunk(req, "]");
    return httpd_resp_sendstr_chunk(req, NULL);
}

static esp_err_t handle_mount(httpd_req_t *req) {
    char info[64];
    sdcard_unmount();
    sdcard_mount(info, sizeof(info));
    httpd_resp_set_status(req, "303 See Other");
    httpd_resp_set_hdr(req, "Location", "/");
    return httpd_resp_send(req, NULL, 0);
}

static esp_err_t handle_download(httpd_req_t *req) {
    char path[288];
    if (!sdcard_is_mounted() || !extract_query_path(req, "f", path, sizeof(path), false)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Bad path");
    }
    FILE *fp = fopen(path, "rb");
    if (!fp) {
        return httpd_resp_send_err(req, HTTPD_404_NOT_FOUND, "Not found");
    }
    httpd_resp_set_type(req, guess_mime_type(path));
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");

    char *chunk = (char *)web_buf_alloc(8192);
    if (!chunk) {
        fclose(fp);
        return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "OOM");
    }
    size_t n;
    while ((n = fread(chunk, 1, 8192, fp)) > 0) {
        if (httpd_resp_send_chunk(req, chunk, (ssize_t)n) != ESP_OK) {
            break;
        }
    }
    free(chunk);
    fclose(fp);
    return httpd_resp_send_chunk(req, NULL, 0);
}

static esp_err_t handle_upload(httpd_req_t *req) {
    char path[288];
    if (!sdcard_is_mounted()) {
        char info[64];
        sdcard_mount(info, sizeof(info));
    }
    if (!sdcard_is_mounted() || !extract_query_path(req, "f", path, sizeof(path), false)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "SD not mounted or bad path");
    }
    ensure_parent_dirs(path);

    FILE *fp = fopen(path, "wb");
    if (!fp) {
        return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "fopen failed");
    }
    char *buf = (char *)web_buf_alloc(8192);
    if (!buf) {
        fclose(fp);
        return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "OOM");
    }
    int remaining = req->content_len;
    int written_total = 0;
    while (remaining > 0) {
        int to_read = remaining > 8192 ? 8192 : remaining;
        int r = httpd_req_recv(req, buf, to_read);
        if (r <= 0) {
            if (r == HTTPD_SOCK_ERR_TIMEOUT) continue;
            free(buf);
            fclose(fp);
            unlink(path);
            return ESP_FAIL;
        }
        if (fwrite(buf, 1, (size_t)r, fp) != (size_t)r) {
            free(buf);
            fclose(fp);
            return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "SD write full/error");
        }
        remaining -= r;
        written_total += r;
    }
    free(buf);
    fclose(fp);
    mark_dirty_if_relevant(path);

    char resp[96];
    snprintf(resp, sizeof(resp), "{\"ok\":true,\"bytes\":%d}", written_total);
    httpd_resp_set_type(req, "application/json; charset=utf-8");
    return httpd_resp_sendstr(req, resp);
}

static esp_err_t handle_api_mkdir(httpd_req_t *req) {
    char path[288];
    if (!sdcard_is_mounted() || !extract_query_path(req, "p", path, sizeof(path), false)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Bad path");
    }
    mkdir_p(path);
    httpd_resp_set_type(req, "application/json; charset=utf-8");
    return httpd_resp_sendstr(req, "{\"ok\":true}");
}

static esp_err_t handle_api_rm(httpd_req_t *req) {
    char path[288];
    if (!sdcard_is_mounted() || !extract_query_path(req, "p", path, sizeof(path), false)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Bad path");
    }
    int rc = rm_recursive(path, 0);
    mark_dirty_if_relevant(path);
    httpd_resp_set_type(req, "application/json; charset=utf-8");
    if (rc == 0) {
        return httpd_resp_sendstr(req, "{\"ok\":true}");
    }
    return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "Delete failed");
}

static esp_err_t handle_api_mv(httpd_req_t *req) {
    char src[288];
    char dst[288];
    if (!sdcard_is_mounted() ||
        !extract_query_path(req, "src", src, sizeof(src), false) ||
        !extract_query_path(req, "dst", dst, sizeof(dst), false)) {
        return httpd_resp_send_err(req, HTTPD_400_BAD_REQUEST, "Bad src/dst");
    }
    int rc = move_path(src, dst);
    mark_dirty_if_relevant(src);
    mark_dirty_if_relevant(dst);
    httpd_resp_set_type(req, "application/json; charset=utf-8");
    if (rc == 0) {
        return httpd_resp_sendstr(req, "{\"ok\":true}");
    }
    return httpd_resp_send_err(req, HTTPD_500_INTERNAL_SERVER_ERROR, "Move/rename failed");
}

// Legacy GET /rm fallback
static esp_err_t handle_legacy_delete(httpd_req_t *req) {
    char path[288];
    if (sdcard_is_mounted() && extract_query_path(req, "f", path, sizeof(path), false)) {
        rm_recursive(path, 0);
        mark_dirty_if_relevant(path);
    }
    httpd_resp_set_status(req, "303 See Other");
    httpd_resp_set_hdr(req, "Location", "/");
    return httpd_resp_send(req, NULL, 0);
}

// ------------------------- Cyberdeck Web Studio SPA -------------------------

static const char * const WEB_UI_CHUNKS[] = {
"<!doctype html><html lang='uk'><head><meta charset='utf-8'>"
"<meta name='viewport' content='width=device-width,initial-scale=1'>"
"<title>P4 Cyberdeck Studio</title><style>"
":root{--bg:#070a10;--panel:#0d131f;--panel2:#131c2e;--bd:#1f2d46;--fg:#d8e2ff;--mut:#7c8db5;--acc:#00f59b;--cyn:#29adff;--red:#ff3366;--yel:#ffd600}"
"*{box-sizing:border-box}body{margin:0;background:var(--bg);color:var(--fg);font:13px/1.45 ui-monospace,SFMono-Regular,Menlo,Consolas,monospace;display:flex;height:100vh;overflow:hidden}"
"button,select,input,textarea{font:inherit;color:var(--fg);background:var(--panel2);border:1px solid var(--bd);border-radius:5px;padding:6px 10px}"
"button{cursor:pointer;transition:.12s}button:hover{border-color:var(--cyn);color:#fff}"
".btn-p{background:var(--acc);color:#04120c;border-color:var(--acc);font-weight:700}.btn-p:hover{filter:brightness(1.1);color:#04120c}"
".btn-c{background:var(--cyn);color:#04101c;border-color:var(--cyn);font-weight:700}.btn-c:hover{color:#04101c;filter:brightness(1.1)}"
".btn-d{color:var(--red);border-color:#491b2c}.btn-d:hover{background:var(--red);color:#fff;border-color:var(--red)}"
"#side{width:228px;background:var(--panel);border-right:1px solid var(--bd);display:flex;flex-direction:column;padding:14px 12px;flex-shrink:0}"
".brand{font-size:14px;font-weight:800;color:var(--acc);letter-spacing:.5px;padding:4px 6px 12px;border-bottom:1px solid var(--bd);margin-bottom:12px}"
".brand span{color:var(--cyn);display:block;font-size:11px;font-weight:400;margin-top:3px}"
".nav-btn{display:flex;align-items:center;gap:9px;width:100%;text-align:left;padding:9px 11px;margin-bottom:5px;background:transparent;border:1px solid transparent;border-radius:6px;color:var(--mut);font-weight:600}"
".nav-btn:hover{background:var(--panel2);color:var(--fg)}.nav-btn.act{background:#13263a;border-color:var(--cyn);color:#fff}"
".sys-box{margin-top:auto;background:var(--bg);border:1px solid var(--bd);border-radius:6px;padding:10px;font-size:11px;color:var(--mut)}"
".sys-box b{color:var(--fg)}.meter{height:5px;background:#182236;border-radius:3px;overflow:hidden;margin:4px 0 8px}.meter>i{display:block;height:100%;background:var(--acc)}"
"#main{flex:1;display:flex;flex-direction:column;overflow:hidden}"
".top{padding:12px 18px;border-bottom:1px solid var(--bd);background:var(--panel);display:flex;align-items:center;justify-content:space-between;gap:12px;flex-wrap:wrap}"
".top h2{margin:0;font-size:15px;color:#fff;display:flex;align-items:center;gap:8px}"
".content{flex:1;overflow:auto;padding:18px}"
".dropzone{border:1.5px dashed #2d466e;background:#0b1220;border-radius:8px;padding:18px;text-align:center;color:var(--mut);margin-bottom:16px;transition:.15s}"
".dropzone.over,.card.over,tr.over,.crumb.over{border-color:var(--acc)!important;background:#0d2622!important;color:#fff}"
".grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(255px,1fr));gap:14px}"
".card{background:var(--panel);border:1px solid var(--bd);border-radius:8px;padding:13px;display:flex;flex-direction:column;gap:10px}"
".card-hd{display:flex;align-items:center;gap:11px}.ico-box{width:42px;height:42px;background:var(--bg);border:1px solid var(--bd);border-radius:6px;display:flex;align-items:center;justify-content:center;flex-shrink:0}"
".ico-box canvas{image-rendering:pixelated;width:32px;height:32px}"
".meta{min-width:0;flex:1}.meta h4{margin:0;font-size:14px;color:#fff;white-space:nowrap;overflow:hidden;text-overflow:ellipsis}"
".badge{display:inline-block;padding:1px 6px;border-radius:4px;font-size:10px;background:#16283f;color:var(--cyn);border:1px solid #234369;margin-right:4px}"
".badge.ok{background:#0e2c22;color:var(--acc);border-color:#1b5c43}"
".thumb{width:100%;height:132px;background:#05070c;border:1px solid var(--bd);border-radius:6px;display:flex;align-items:center;justify-content:center;overflow:hidden}"
".thumb img{max-width:100%;max-height:100%;object-fit:contain;image-rendering:auto}"
".acts{display:flex;gap:6px;flex-wrap:wrap;margin-top:auto}.acts button{flex:1;padding:5px 7px;font-size:12px}"
"table{width:100%;border-collapse:collapse;background:var(--panel);border:1px solid var(--bd);border-radius:8px;overflow:hidden}"
"th,td{padding:8px 11px;border-bottom:1px solid #162033;text-align:left}th{background:#101827;color:var(--mut);font-size:11px;text-transform:uppercase}"
"tr:hover td{background:#111a2b}.fname{color:#fff;cursor:pointer;font-weight:600;display:inline-flex;align-items:center;gap:7px}.fname:hover{color:var(--acc)}"
".fname.dir{color:var(--cyn)}.crumbs{display:flex;align-items:center;gap:4px;flex-wrap:wrap;margin-bottom:12px}"
".crumb{padding:4px 8px;background:var(--panel);border:1px solid var(--bd);border-radius:5px;cursor:pointer;color:var(--cyn)}.crumb:hover{border-color:var(--cyn)}"
".pills{display:flex;gap:6px;flex-wrap:wrap;margin-bottom:12px}.pill{font-size:11px;padding:3px 8px;border-radius:12px;background:var(--panel2);color:var(--mut);cursor:pointer;border:1px solid var(--bd)}.pill:hover{color:#fff}"
"#prog-dock{position:fixed;right:18px;bottom:18px;width:340px;background:#0e1726;border:1px solid var(--cyn);border-radius:8px;padding:12px 14px;box-shadow:0 10px 30px rgba(0,0,0,.65);display:none;z-index:90}"
".pbar{height:8px;background:#070b12;border:1px solid var(--bd);border-radius:4px;overflow:hidden;margin:7px 0}.pbar>div{height:100%;width:0%;background:linear-gradient(90deg,var(--cyn),var(--acc));transition:width .08s}"
".modal-bg{position:fixed;inset:0;background:rgba(3,6,12,.78);display:none;align-items:center;justify-content:center;z-index:80;padding:16px}"
".modal{background:var(--panel);border:1px solid var(--bd);border-radius:10px;max-width:860px;width:100%;max-height:92vh;display:flex;flex-direction:column;overflow:hidden;box-shadow:0 16px 48px rgba(0,0,0,.75)}"
".modal-hd{padding:12px 16px;border-bottom:1px solid var(--bd);display:flex;align-items:center;justify-content:space-between;background:#101828}"
".modal-bd{padding:16px;overflow:auto;flex:1}.modal-ft{padding:11px 16px;border-top:1px solid var(--bd);display:flex;justify-content:flex-end;gap:8px;background:#101828}"
"textarea.ed{width:100%;height:370px;background:#060910;color:#d9e6ff;font:13px/1.5 ui-monospace,SFMono-Regular,Menlo,monospace;padding:12px;resize:vertical;tab-size:4}"
".row2{display:flex;gap:16px;flex-wrap:wrap}.col{flex:1;min-width:250px}"
".pal-grid{display:grid;grid-template-columns:repeat(16,16px);gap:1px;background:#060910;padding:4px;border:1px solid var(--bd);border-radius:5px;width:max-content}"
".sw{width:16px;height:14px;cursor:pointer;border:1px solid transparent}.sw.sel{border-color:#fff;transform:scale(1.15)}"
".toast{position:fixed;left:50%;bottom:18px;transform:translateX(-50%);background:#13263a;border:1px solid var(--acc);color:#fff;padding:8px 16px;border-radius:6px;display:none;z-index:95;font-weight:600}"
".cf-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(320px,1fr));gap:14px}.card h3{margin:0;font-size:13px;color:#fff}"
".cf-row{display:flex;align-items:center;gap:10px}.cf-row>span{color:var(--mut);min-width:118px}.cf-row input,.cf-row select{flex:1;min-width:0}"
".cf-row input[type=range]{padding:0}.cf-row b{min-width:34px;text-align:right}.cf-row input[type=checkbox]{flex:0 0 18px;height:18px}"
".cf-colors{display:grid;grid-template-columns:repeat(auto-fill,minmax(240px,1fr));gap:8px}"
".cf-col{display:flex;align-items:center;gap:8px}.cf-col input[type=color]{width:40px;height:30px;padding:2px;cursor:pointer}"
".cf-hex{width:94px;text-transform:uppercase}.cf-hex.bad{border-color:var(--red)}.cf-col i{color:var(--mut);font-style:normal;font-size:11px}"
".cf-prev{border:1px solid;border-radius:6px;overflow:hidden;font-size:12px;max-width:520px}"
"</style></head><body>",

"<aside id='side'>"
"<div class='brand'>P4 CYBERDECK<span>Web Studio // microSD</span></div>"
"<button class='nav-btn act' id='nav-apps' onclick=\"switchTab('apps')\">&#9889; Apps (.elf)</button>"
"<button class='nav-btn' id='nav-images' onclick=\"switchTab('images')\">&#128444; Images (/img)</button>"
"<button class='nav-btn' id='nav-files' onclick=\"switchTab('files')\">&#128193; Files (microSD)</button>"
"<button class='nav-btn' id='nav-config' onclick=\"switchTab('config')\">&#9881; Config &amp; Theme</button>"
"<div class='sys-box'>"
"<div id='st-card'><b>SD:</b> ...</div>"
"<div class='meter'><i id='m-sd' style='width:0%'></i></div>"
"<div id='st-ram'><b>PSRAM:</b> ...</div>"
"<div style='margin-top:8px;display:flex;gap:6px'>"
"<button style='flex:1;padding:4px' onclick='refreshAll()'>&#8635; Sync</button>"
"<button style='flex:1;padding:4px' onclick=\"location.href='/mount'\">Remount</button>"
"</div></div></aside>"

"<div id='main'>"
"<div class='top'><h2 id='view-title'>Apps</h2><div id='top-actions' style='display:flex;gap:8px;align-items:center'></div></div>"
"<div class='content' id='view-body'></div>"
"</div>"

"<div id='prog-dock'>"
"<div style='display:flex;justify-content:space-between;font-size:12px'><b id='pg-name'>Uploading...</b><span id='pg-pct'>0%</span></div>"
"<div class='pbar'><div id='pg-bar'></div></div>"
"<div style='display:flex;justify-content:space-between;font-size:11px;color:var(--mut)'><span id='pg-bytes'>0 / 0 KB</span><span id='pg-spd'>0 KB/s</span></div>"
"</div>"
"<div class='toast' id='toast'></div>"
"<input type='file' id='hid-elf' accept='.elf' multiple style='display:none'>"
"<input type='file' id='hid-img' accept='image/*' multiple style='display:none'>"
"<input type='file' id='hid-files' multiple style='display:none'>"
"<input type='file' id='hid-ico-imp' accept='image/*,.ico' style='display:none'>",

"<!-- Text / Config Editor Modal -->"
"<div class='modal-bg' id='md-text'><div class='modal'>"
"<div class='modal-hd'><b id='tx-title'>Edit File</b><button onclick=\"closeModal('md-text')\">&#10005;</button></div>"
"<div class='modal-bd'>"
"<div id='tx-alias-bar' style='display:none;margin-bottom:10px;padding:9px;background:var(--bg);border:1px solid var(--bd);border-radius:6px;align-items:center;gap:8px;flex-wrap:wrap'>"
"<span style='color:var(--cyn);font-weight:700'>Desktop / Shell Alias:</span>"
"<input id='tx-alias-name' placeholder='alias' style='width:110px'>"
"<span>=</span><input id='tx-alias-cmd' placeholder='/apps/app.elf' style='flex:1;min-width:160px'>"
"<span style='font-size:11px;color:var(--mut)'>(saved to /user/aliases.ini)</span></div>"
"<textarea class='ed' id='tx-area' spellcheck='false'></textarea>"
"</div>"
"<div class='modal-ft'><span id='tx-hint' style='margin-right:auto;color:var(--mut);font-size:11px;align-self:center'>Ctrl+S / Cmd+S to save</span>"
"<button onclick=\"closeModal('md-text')\">Cancel</button>"
"<button class='btn-p' onclick='saveTextModal()'>Save File</button></div>"
"</div></div>"

"<!-- Icon (.ico) Pixel Editor Modal -->"
"<div class='modal-bg' id='md-ico'><div class='modal'>"
"<div class='modal-hd'><b id='ic-title'>Edit 16x16 Icon</b><button onclick=\"closeModal('md-ico')\">&#10005;</button></div>"
"<div class='modal-bd'><div class='row2'>"
"<div style='display:flex;flex-direction:column;align-items:center;gap:10px'>"
"<canvas id='ic-cv' width='320' height='320' style='background:#0a0e17;border:1px solid var(--cyn);cursor:crosshair;touch-action:none'></canvas>"
"<div style='display:flex;gap:8px;align-items:center;flex-wrap:wrap'>"
"<label><input type='checkbox' id='ic-grid' checked onchange='drawIcoEditor()'> Grid</label>"
"<button onclick=\"icoSetTool('draw')\" id='ic-t-draw' class='btn-c'>Draw</button>"
"<button onclick=\"icoSetTool('erase')\" id='ic-t-erase'>Transp (T)</button>"
"<button onclick=\"icoSetTool('pick')\" id='ic-t-pick'>Eyedrop</button>"
"<button onclick='icoClear()'>Clear</button>"
"</div></div>"
"<div class='col' style='display:flex;flex-direction:column;gap:10px'>"
"<div style='display:flex;align-items:center;gap:14px;background:var(--bg);padding:10px;border:1px solid var(--bd);border-radius:6px'>"
"<div><div style='font-size:11px;color:var(--mut)'>2x Desktop</div><canvas id='ic-pv2' width='32' height='32' style='border:1px solid var(--bd);margin-top:3px'></canvas></div>"
"<div><div style='font-size:11px;color:var(--mut)'>1x Raw</div><canvas id='ic-pv1' width='16' height='16' style='border:1px solid var(--bd);margin-top:3px'></canvas></div>"
"<div style='flex:1'><div id='ic-col-lbl' style='font-weight:700'>#00F59B</div>"
"<button style='margin-top:5px;width:100%' onclick=\"document.getElementById('hid-ico-imp').click()\">&#128229; Import PNG/JPG/ICO</button></div>"
"</div>"
"<div style='font-size:11px;color:var(--mut)'>8-Bit Cyberdeck Palette (256 colors + Transparent):</div>"
"<div class='pal-grid' id='ic-pal'></div>"
"</div></div></div>"
"<div class='modal-ft'><span style='margin-right:auto;color:var(--mut);font-size:11px;align-self:center'>Tip: Drag & drop any image onto this window to auto-convert to 16x16!</span>"
"<button onclick=\"closeModal('md-ico')\">Cancel</button>"
"<button class='btn-p' onclick='saveIcoModal()'>Save .ico</button></div>"
"</div></div>",

"<!-- Image Converter & Compressor Modal -->"
"<div class='modal-bg' id='md-img'><div class='modal'>"
"<div class='modal-hd'><b id='im-title'>Convert & Compress Image for Cyberdeck</b><button onclick=\"closeModal('md-img')\">&#10005;</button></div>"
"<div class='modal-bd'><div class='row2'>"
"<div style='flex:1.2;min-width:280px;display:flex;flex-direction:column;align-items:center;gap:8px'>"
"<div style='background:#05070c;border:1px solid var(--bd);border-radius:6px;padding:8px;max-width:100%;overflow:auto'>"
"<canvas id='im-cv' width='480' height='284' style='max-width:100%;height:auto;display:block'></canvas></div>"
"<div id='im-ram-badge' class='badge ok' style='font-size:12px;padding:4px 10px'>Output: 134 KB | Fits safely in RAM</div>"
"<div id='im-src-info' style='font-size:11px;color:var(--mut)'></div>"
"</div>"
"<div class='col' style='display:flex;flex-direction:column;gap:10px'>"
"<div><label style='display:block;font-size:11px;color:var(--mut);margin-bottom:3px'>Target Preset / Resolution</label>"
"<select id='im-preset' style='width:100%' onchange='renderImgConvertPreview()'>"
"<option value='480x284'>480 x 284 — Wallpaper (Desktop & Terminal)</option>"
"<option value='480x264'>480 x 264 — Paint.elf Canvas (.bmp)</option>"
"<option value='480x320'>480 x 320 — Full ILI9488 LCD</option>"
"<option value='240x142'>240 x 142 — Compact Retro (34 KB)</option>"
"<option value='auto'>Auto Fit Original (clamped &le; 640x480)</option>"
"</select></div>"
"<div><label style='display:block;font-size:11px;color:var(--mut);margin-bottom:3px'>Format & Memory Compression</label>"
"<select id='im-fmt' style='width:100%' onchange='renderImgConvertPreview()'>"
"<option value='bmp8_adapt'>8-bit Adaptive BMP (256 colors, ~134 KB, Fastest!)</option>"
"<option value='bmp8_cyber'>8-bit Cyberdeck Palette BMP (Paint-compatible)</option>"
"<option value='bmp24'>24-bit TrueColor BMP (~400 KB, zero quantization)</option>"
"</select></div>"
"<div style='display:flex;gap:10px'>"
"<div style='flex:1'><label style='display:block;font-size:11px;color:var(--mut);margin-bottom:3px'>Aspect Fit</label>"
"<select id='im-fit' style='width:100%' onchange='renderImgConvertPreview()'>"
"<option value='cover'>Cover (Center Crop)</option>"
"<option value='contain'>Contain (Letterbox)</option>"
"<option value='stretch'>Stretch</option>"
"</select></div>"
"<div style='display:flex;flex-direction:column;justify-content:flex-end;gap:4px'>"
"<label style='font-size:12px'><input type='checkbox' id='im-dither' checked onchange='renderImgConvertPreview()'> Floyd-Steinberg Dither</label>"
"<label style='font-size:12px'><input type='checkbox' id='im-nearest' onchange='renderImgConvertPreview()'> Pixel-Art Crisp</label>"
"</div></div>"
"<div><label style='display:block;font-size:11px;color:var(--mut);margin-bottom:3px'>Save Filename in /img/</label>"
"<input id='im-outname' style='width:100%'></div>"
"<label style='background:var(--bg);padding:8px 10px;border:1px solid var(--bd);border-radius:6px;cursor:pointer'>"
"<input type='checkbox' id='im-setwp' checked> <b>Set as active Wallpaper immediately</b> (/user/config.ini)</label>"
"</div></div></div>"
"<div class='modal-ft'><span id='im-q-lbl' style='margin-right:auto;color:var(--mut);font-size:11px;align-self:center'></span>"
"<button onclick=\"closeModal('md-img')\">Cancel</button>"
"<button class='btn-p' onclick='confirmImgConvertUpload()'>Convert & Upload</button></div>"
"</div></div>"

"<!-- Image Quick Preview Modal -->"
"<div class='modal-bg' id='md-viewimg'><div class='modal' style='max-width:620px'>"
"<div class='modal-hd'><b id='vi-title'>Preview</b><button onclick=\"closeModal('md-viewimg')\">&#10005;</button></div>"
"<div class='modal-bd' style='text-align:center;background:#05070c'><img id='vi-img' style='max-width:100%;max-height:68vh'></div>"
"<div class='modal-ft'><button class='btn-c' id='vi-wpbtn'>Set as Wallpaper</button><button onclick=\"closeModal('md-viewimg')\">Close</button></div>"
"</div></div>",

"<script>\n"
"const NL = String.fromCharCode(10);\n"
"const PAL256 = (() => {\n"
"  const b16 = [[7,10,16],[29,43,83],[126,37,83],[0,135,81],[171,82,54],[95,87,79],[194,195,199],[255,241,232],[255,0,77],[255,163,0],[255,236,39],[0,245,155],[41,173,255],[131,118,156],[255,119,168],[255,204,170]];\n"
"  const p = new Array(256);\n"
"  for (let i=0;i<16;i++) p[i]=b16[i];\n"
"  for (let r=0;r<14;r++) for (let c=0;c<16;c++) {\n"
"    const h=c*96, s=(h>>8), f=h&255;\n"
"    let hr=0,hg=0,hb=0;\n"
"    if(s===0){hr=255;hg=f;hb=0}else if(s===1){hr=255-f;hg=255;hb=0}else if(s===2){hr=0;hg=255;hb=f}\n"
"    else if(s===3){hr=0;hg=255-f;hb=255}else if(s===4){hr=f;hg=0;hb=255}else{hr=255;hg=0;hb=255-f}\n"
"    let R,G,B;\n"
"    if(r<6){const k=52+r*36;R=(hr*k/255)|0;G=(hg*k/255)|0;B=(hb*k/255)|0}\n"
"    else if(r===6){R=hr;G=hg;B=hb}\n"
"    else if(r<11){const t=56+(r-7)*51;R=(hr+(255-hr)*t/255)|0;G=(hg+(255-hg)*t/255)|0;B=(hb+(255-hb)*t/255)|0}\n"
"    else{const g=72+(r-11)*56;R=((hr*115+g*140)/255)|0;G=((hg*115+g*140)/255)|0;B=((hb*115+g*140)/255)|0}\n"
"    p[16+r*16+c]=[R,G,B];\n"
"  }\n"
"  for(let g=0;g<15;g++){const v=Math.round(g*255/14);p[240+g]=[v,v,v];}\n"
"  p[255]=[224,232,240];\n"
"  return p;\n"
"})();\n"
"\n"
"let curTab = 'apps', curDir = '', sysStatus = {};\n"
"let aliasesMap = {}, activeWallpaper = '';\n"
"\n"
"function toast(msg) {\n"
"  const el = document.getElementById('toast');\n"
"  el.textContent = msg; el.style.display = 'block';\n"
"  clearTimeout(el._t); el._t = setTimeout(() => el.style.display='none', 2600);\n"
"}\n"
"function closeModal(id){ document.getElementById(id).style.display='none'; }\n"
"function openModal(id){ document.getElementById(id).style.display='flex'; }\n"
"function fmtSize(b){\n"
"  if(b<1024) return b+' B';\n"
"  if(b<1048576) return (b/1024).toFixed(1)+' KB';\n"
"  return (b/1048576).toFixed(2)+' MB';\n"
"}\n"
"function escHtml(s){ return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;').replace(/\"/g,'&quot;'); }\n"
"\n"
"// XHR Upload with live Progress Bar\n"
"function uploadWithProgress(relPath, blobOrFile, labelIdx, labelTotal) {\n"
"  return new Promise((resolve, reject) => {\n"
"    const dock = document.getElementById('prog-dock');\n"
"    const bar = document.getElementById('pg-bar');\n"
"    const nm = document.getElementById('pg-name');\n"
"    const pctEl = document.getElementById('pg-pct');\n"
"    const byEl = document.getElementById('pg-bytes');\n"
"    const spEl = document.getElementById('pg-spd');\n"
"    const prefix = (labelTotal && labelTotal > 1) ? ('['+labelIdx+'/'+labelTotal+'] ') : '';\n"
"    const shortName = relPath.split('/').pop();\n"
"    dock.style.display = 'block';\n"
"    nm.textContent = prefix + shortName;\n"
"    bar.style.width = '0%'; pctEl.textContent = '0%';\n"
"    const t0 = performance.now();\n"
"    const xhr = new XMLHttpRequest();\n"
"    xhr.open('POST', '/up?f=' + encodeURIComponent(relPath), true);\n"
"    xhr.upload.onprogress = (e) => {\n"
"      if (e.lengthComputable) {\n"
"        const pct = Math.min(100, Math.round(e.loaded * 100 / Math.max(1, e.total)));\n"
"        bar.style.width = pct + '%'; pctEl.textContent = pct + '%';\n"
"        byEl.textContent = (e.loaded/1024).toFixed(1) + ' / ' + (e.total/1024).toFixed(1) + ' KB';\n"
"        const dt = Math.max(0.05, (performance.now() - t0) / 1000);\n"
"        spEl.textContent = ((e.loaded/1024)/dt).toFixed(1) + ' KB/s';\n"
"      }\n"
"    };\n"
"    xhr.onload = () => {\n"
"      bar.style.width = '100%'; pctEl.textContent = '100%';\n"
"      setTimeout(() => { dock.style.display = 'none'; }, 550);\n"
"      if (xhr.status >= 200 && xhr.status < 300) resolve(xhr.responseText);\n"
"      else reject(new Error('HTTP ' + xhr.status));\n"
"    };\n"
"    xhr.onerror = () => { dock.style.display = 'none'; reject(new Error('Network error')); };\n"
"    xhr.send(blobOrFile);\n"
"  });\n"
"}\n"
"\n"
"async function apiLs(d) {\n"
"  const r = await fetch('/api/ls?d=' + encodeURIComponent(d || ''));\n"
"  return r.ok ? r.json() : [];\n"
"}\n"
"async function apiTextOpt(relPath) {\n"
"  const r = await fetch('/dl?f=' + encodeURIComponent(relPath));\n"
"  return r.ok ? r.text() : null;\n"
"}\n"
"async function apiBytesOpt(relPath) {\n"
"  const r = await fetch('/dl?f=' + encodeURIComponent(relPath));\n"
"  return r.ok ? new Uint8Array(await r.arrayBuffer()) : null;\n"
"}\n"
"async function loadSystemMeta() {\n"
"  try {\n"
"    const r = await fetch('/api/status');\n"
"    if (r.ok) {\n"
"      sysStatus = await r.json();\n"
"      const used = Math.max(0, (sysStatus.sd_total_mb||0) - (sysStatus.sd_free_mb||0));\n"
"      const pct = sysStatus.sd_total_mb ? Math.min(100, Math.round(used*100/sysStatus.sd_total_mb)) : 0;\n"
"      document.getElementById('st-card').innerHTML = '<b>SD:</b> ' + (sysStatus.sd_free_mb||0) + ' / ' + (sysStatus.sd_total_mb||0) + ' MB free';\n"
"      document.getElementById('m-sd').style.width = pct + '%';\n"
"      document.getElementById('st-ram').innerHTML = '<b>PSRAM:</b> ' + ((sysStatus.psram_free_kb||0)/1024).toFixed(1) + ' MB | <b>SRAM:</b> ' + (sysStatus.sram_free_kb||0) + ' KB';\n"
"    }\n"
"  } catch(e){}\n"
"  aliasesMap = {};\n"
"  const alTxt = await apiTextOpt('user/aliases.ini');\n"
"  if (alTxt) {\n"
"    for (const ln of alTxt.split(NL)) {\n"
"      const t = ln.trim(); if(!t || t[0]==='#' || t[0]===';') continue;\n"
"      const eq = t.indexOf('='); if(eq<1) continue;\n"
"      const k = t.slice(0,eq).trim().replace(/^alias\\s+/,'');\n"
"      const v = t.slice(eq+1).trim().replace(/^['\"]|['\"]$/g,'');\n"
"      if(k && v) aliasesMap[k] = v;\n"
"    }\n"
"  }\n"
"  activeWallpaper = '';\n"
"  const cfgTxt = await apiTextOpt('user/config.ini');\n"
"  if (cfgTxt) {\n"
"    for (const ln of cfgTxt.split(NL)) {\n"
"      const t = ln.trim(); if(!t || t[0]==='#' || t[0]===';') continue;\n"
"      const eq = t.indexOf('='); if(eq<1) continue;\n"
"      const k = t.slice(0,eq).trim().toLowerCase();\n"
"      if (k==='wallpaper' || k==='bg_image') {\n"
"        activeWallpaper = t.slice(eq+1).split(';')[0].trim().replace(/^['\"]|['\"]$/g,'');\n"
"      }\n"
"    }\n"
"  }\n"
"}\n",

"function nearestPalIdx(r,g,b,maxIdx=254) {\n"
"  let bi=0, bd=1e9;\n"
"  for(let i=0;i<=maxIdx;i++){\n"
"    const p=PAL256[i], dr=r-p[0], dg=g-p[1], db=b-p[2], d=dr*dr+dg*dg+db*db;\n"
"    if(d<bd){bd=d;bi=i;}\n"
"  }\n"
"  return bi;\n"
"}\n"
"function parseIcoBytes(bytes, fallbackName) {\n"
"  const px = new Uint8Array(256); px.fill(255);\n"
"  if (!bytes || !bytes.length) return proceduralIcon(fallbackName);\n"
"  if (bytes.length >= 22 && bytes[0]===0 && bytes[1]===0 && bytes[2]===1 && bytes[3]===0) {\n"
"    const cnt = bytes[4] | (bytes[5]<<8);\n"
"    let off = 0, sz = 0;\n"
"    for(let i=0;i<cnt && 6+i*16+16<=bytes.length;i++){\n"
"      const eo = 6+i*16, ew = bytes[eo]||256, eh = bytes[eo+1]||256;\n"
"      const s = bytes[eo+8]|(bytes[eo+9]<<8)|(bytes[eo+10]<<16)|(bytes[eo+11]<<24);\n"
"      const o = bytes[eo+12]|(bytes[eo+13]<<8)|(bytes[eo+14]<<16)|(bytes[eo+15]<<24);\n"
"      if(s>=40 && o+s<=bytes.length && bytes[o]!==0x89){ if(!off || (ew===16 && eh===16)){off=o;sz=s;if(ew===16&&eh===16)break;} }\n"
"    }\n"
"    if(off){\n"
"      const dv = new DataView(bytes.buffer, bytes.byteOffset+off, sz);\n"
"      const hsz = dv.getUint32(0,true), w = Math.abs(dv.getInt32(4,true)), hr = dv.getInt32(8,true), h = Math.abs(hr)>>1;\n"
"      const bpp = dv.getUint16(14,true), clr = dv.getUint32(32,true);\n"
"      const palN = bpp<=8 ? (clr>0&&clr<=(1<<bpp)?clr:(1<<bpp)) : clr;\n"
"      const pxOff = hsz + palN*4, xStr = ((w*bpp+31)>>5)*4, aOff = pxOff + xStr*h, aStr = ((w+31)>>5)*4;\n"
"      let hasA = false;\n"
"      if(bpp===32){ for(let r=0;r<h;r++) for(let c=0;c<w;c++) if(bytes[off+pxOff+r*xStr+c*4+3]!==0) hasA=true; }\n"
"      for(let ty=0;ty<16;ty++){\n"
"        const sy = Math.floor(ty*h/16), dr = hr<0 ? sy : (h-1-sy), ro = off+pxOff+dr*xStr;\n"
"        for(let tx=0;tx<16;tx++){\n"
"          const sx = Math.floor(tx*w/16);\n"
"          if((bpp<32||!hasA) && aOff+aStr*h<=sz){\n"
"            const ab = bytes[off+aOff+dr*aStr+(sx>>3)];\n"
"            if((ab>>(7-(sx&7)))&1){ px[ty*16+tx]=255; continue; }\n"
"          }\n"
"          let r=0,g=0,b=0,a=255;\n"
"          if(bpp===32){const o=ro+sx*4;b=bytes[o];g=bytes[o+1];r=bytes[o+2];a=hasA?bytes[o+3]:255;}\n"
"          else if(bpp===24){const o=ro+sx*3;b=bytes[o];g=bytes[o+1];r=bytes[o+2];}\n"
"          else if(bpp===8){const ci=bytes[ro+sx],po=off+hsz+ci*4;b=bytes[po];g=bytes[po+1];r=bytes[po+2];}\n"
"          else if(bpp===4){const by=bytes[ro+(sx>>1)],ci=(sx&1)?(by&15):(by>>4),po=off+hsz+ci*4;b=bytes[po];g=bytes[po+1];r=bytes[po+2];}\n"
"          px[ty*16+tx] = a<96 ? 255 : nearestPalIdx(r,g,b,254);\n"
"        }\n"
"      }\n"
"      return px;\n"
"    }\n"
"  }\n"
"  const txt = new TextDecoder().decode(bytes);\n"
"  const is8 = txt.includes('#ICO8');\n"
"  let row = 0;\n"
"  for (const raw of txt.split(NL)) {\n"
"    if (row >= 16) break;\n"
"    const t = raw.replace(/\\r/g,'').trim();\n"
"    if (!t || t[0]==='#' || t[0]===';') continue;\n"
"    if (is8 || t.includes(' ')) {\n"
"      const toks = t.split(/\\s+/).slice(0,16);\n"
"      for(let c=0;c<toks.length;c++){\n"
"        const tk=toks[c]; px[row*16+c] = (tk==='.'||tk==='..') ? 255 : (parseInt(tk,16)&255);\n"
"      }\n"
"    } else {\n"
"      for(let c=0;c<Math.min(16,t.length);c++){\n"
"        const ch=t[c], v=parseInt(ch,16);\n"
"        px[row*16+c] = Number.isNaN(v) ? 255 : v;\n"
"      }\n"
"    }\n"
"    row++;\n"
"  }\n"
"  return px;\n"
"}\n"
"function proceduralIcon(name) {\n"
"  const px = new Uint8Array(256); px.fill(255);\n"
"  const cols = [12,3,9,2,1,8]; let h=2166136261>>>0;\n"
"  for(const ch of (name||'app').toLowerCase()){ h ^= ch.charCodeAt(0); h = Math.imul(h,16777619)>>>0; }\n"
"  const bar = cols[h % cols.length];\n"
"  for(let r=2;r<=13;r++) for(let c=1;c<=13;c++) {\n"
"    px[r*16+c] = (r===2||r===13||c===1||c===13) ? 0 : (r<=4 ? (c===12&&r===3?8:bar) : (r===5?6:7));\n"
"  }\n"
"  return px;\n"
"}\n"
"function drawIconToCanvas(cv, px, scale, checker) {\n"
"  const ctx = cv.getContext('2d'); ctx.clearRect(0,0,cv.width,cv.height);\n"
"  for(let y=0;y<16;y++) for(let x=0;x<16;x++) {\n"
"    const v = px[y*16+x];\n"
"    if (v === 255) {\n"
"      if (checker) {\n"
"        ctx.fillStyle = ((x+y)&1) ? '#1e2636' : '#121824';\n"
"        ctx.fillRect(x*scale, y*scale, scale, scale);\n"
"      }\n"
"    } else {\n"
"      const c = PAL256[v];\n"
"      ctx.fillStyle = 'rgb('+c[0]+','+c[1]+','+c[2]+')';\n"
"      ctx.fillRect(x*scale, y*scale, scale, scale);\n"
"    }\n"
"  }\n"
"}\n",

"// ==================== TAB 1: APPS (.elf) ====================\n"
"async function renderAppsView() {\n"
"  document.getElementById('view-title').textContent = 'Apps (/apps/*.elf)';\n"
"  document.getElementById('top-actions').innerHTML = \"<button class='btn-p' onclick=\\\"document.getElementById('hid-elf').click()\\\">+ Upload / Update .elf</button>\";\n"
"  const body = document.getElementById('view-body');\n"
"  body.innerHTML = \"<div class='dropzone' id='elf-dz'><b>Drag & drop .elf binaries here</b> to install or update immediately (with progress bar)</div><div class='grid' id='apps-grid'>Loading...</div>\";\n"
"  const dz = document.getElementById('elf-dz');\n"
"  bindDropZone(dz, (files) => uploadElfBatch(files));\n"
"  const list = (await apiLs('apps')).filter(e => !e.dir && e.name.toLowerCase().endsWith('.elf')).sort((a,b)=>a.name.localeCompare(b.name));\n"
"  const grid = document.getElementById('apps-grid');\n"
"  if (!list.length) { grid.innerHTML = '<div style=\"color:var(--mut)\">No .elf apps in /apps yet. Drag & drop an .elf file above!</div>'; return; }\n"
"  grid.innerHTML = '';\n"
"  for (const app of list) {\n"
"    const stem = app.name.replace(/\\.elf$/i, '');\n"
"    let matchedAlias = '';\n"
"    for (const [al, target] of Object.entries(aliasesMap)) {\n"
"      if (target.toLowerCase().includes(app.name.toLowerCase())) { matchedAlias = al; break; }\n"
"    }\n"
"    const iconKey = matchedAlias || stem;\n"
"    const card = document.createElement('div');\n"
"    card.className = 'card';\n"
"    card.innerHTML = \"<div class='card-hd'><div class='ico-box'><canvas width='32' height='32'></canvas></div>\" +\n"
"      \"<div class='meta'><h4>\" + escHtml(app.name) + \"</h4>\" +\n"
"      \"<div><span class='badge'>\" + fmtSize(app.size) + \"</span>\" +\n"
"      (matchedAlias ? (\"<span class='badge ok'>alias: \" + escHtml(matchedAlias) + \"</span>\") : \"<span class='badge'>no alias</span>\") +\n"
"      \"</div></div></div>\" +\n"
"      \"<div style='font-size:11px;color:var(--mut)'>Drop .elf on card to update &bull; cfg: /user/.config/\" + escHtml(stem) + \".ini</div>\" +\n"
"      \"<div class='acts'>\" +\n"
"      \"<button onclick=\\\"openIcoEditor('\" + escHtml(iconKey) + \"','\" + escHtml(stem) + \"')\\\">&#127912; Icon</button>\" +\n"
"      \"<button onclick=\\\"openAppConfig('\" + escHtml(stem) + \"','\" + escHtml(app.name) + \"','\" + escHtml(matchedAlias) + \"')\\\">&#9881; Config</button>\" +\n"
"      \"<button class='btn-d' onclick=\\\"deleteApp('\" + escHtml(app.name) + \"','\" + escHtml(matchedAlias) + \"')\\\">&#128465; Del</button>\" +\n"
"      \"</div>\";\n"
"    grid.appendChild(card);\n"
"    bindDropZone(card, (files) => uploadElfBatch(files, app.name));\n"
"    const cv = card.querySelector('canvas');\n"
"    if (stem === 'desktop') {\n"
"      drawIconToCanvas(cv, proceduralIcon('desktop'), 2, false);\n"
"    } else {\n"
"      apiBytesOpt('user/icons/' + iconKey + '.ico').then(b => {\n"
"        if (!b && iconKey !== stem) return apiBytesOpt('user/icons/' + stem + '.ico');\n"
"        return b;\n"
"      }).then(b => drawIconToCanvas(cv, parseIcoBytes(b, iconKey), 2, false));\n"
"    }\n"
"  }\n"
"}\n"
"\n"
"async function uploadElfBatch(fileList, forceTargetName) {\n"
"  const files = Array.from(fileList).filter(f => forceTargetName || f.name.toLowerCase().endsWith('.elf'));\n"
"  if (!files.length) { toast('Drop .elf files here'); return; }\n"
"  for (let i=0; i<files.length; i++) {\n"
"    const f = files[i];\n"
"    const target = forceTargetName || f.name;\n"
"    await uploadWithProgress('apps/' + target, f, i+1, files.length);\n"
"    const stem = target.replace(/\\.elf$/i, '');\n"
"    if (stem !== 'desktop' && !Object.values(aliasesMap).some(v => v.toLowerCase().includes(target.toLowerCase()))) {\n"
"      await ensureAppAlias(stem, '/apps/' + target);\n"
"    }\n"
"  }\n"
"  toast('Updated ' + files.length + ' app(s)!');\n"
"  await refreshAll();\n"
"}\n"
"async function ensureAppAlias(alias, cmd) {\n"
"  let txt = (await apiTextOpt('user/aliases.ini')) || ('# P4 Cyberdeck Command Aliases' + NL);\n"
"  if (!txt.endsWith(NL)) txt += NL;\n"
"  txt += alias + ' = ' + cmd + NL;\n"
"  await uploadWithProgress('user/aliases.ini', new Blob([txt], {type:'text/plain'}), 1, 1);\n"
"}\n"
"async function deleteApp(appName, aliasName) {\n"
"  if (!confirm('Delete /apps/' + appName + '?')) return;\n"
"  await fetch('/api/rm?p=' + encodeURIComponent('apps/' + appName), {method:'POST'});\n"
"  if (aliasName && confirm('Also remove alias \"' + aliasName + '\" from /user/aliases.ini?')) {\n"
"    const txt = await apiTextOpt('user/aliases.ini');\n"
"    if (txt) {\n"
"      const keep = txt.split(NL).filter(ln => {\n"
"        const t = ln.trim(); if(!t||t[0]==='#') return true;\n"
"        const k = (t.split('=')[0]||'').trim().replace(/^alias\\s+/,'');\n"
"        return k !== aliasName;\n"
"      }).join(NL);\n"
"      await uploadWithProgress('user/aliases.ini', new Blob([keep], {type:'text/plain'}), 1, 1);\n"
"    }\n"
"  }\n"
"  toast('Deleted ' + appName);\n"
"  await refreshAll();\n"
"}\n",

"// ---------- App Config & General Text Editor Modal ----------\n"
"let txCtx = { path: '', isAppCfg: false, origAlias: '' };\n"
"async function openAppConfig(stem, appFile, curAlias) {\n"
"  const cfgPath = 'user/.config/' + stem + '.ini';\n"
"  let txt = await apiTextOpt(cfgPath);\n"
"  if (txt === null) {\n"
"    txt = '# Configuration for ' + appFile + ' (/sdcard/' + cfgPath + ')' + NL + NL;\n"
"  }\n"
"  txCtx = { path: cfgPath, isAppCfg: (stem !== 'desktop'), origAlias: curAlias || '', stem, appFile };\n"
"  document.getElementById('tx-title').textContent = 'App Config — /' + cfgPath;\n"
"  const ab = document.getElementById('tx-alias-bar');\n"
"  if (stem !== 'desktop') {\n"
"    ab.style.display = 'flex';\n"
"    document.getElementById('tx-alias-name').value = curAlias || stem;\n"
"    document.getElementById('tx-alias-cmd').value = curAlias ? (aliasesMap[curAlias] || ('/apps/' + appFile)) : ('/apps/' + appFile);\n"
"  } else {\n"
"    ab.style.display = 'none';\n"
"  }\n"
"  document.getElementById('tx-area').value = txt;\n"
"  openModal('md-text');\n"
"}\n"
"async function openTextEditor(relPath) {\n"
"  const txt = await apiTextOpt(relPath);\n"
"  txCtx = { path: relPath, isAppCfg: false, origAlias: '' };\n"
"  document.getElementById('tx-title').textContent = 'Edit — /' + relPath;\n"
"  document.getElementById('tx-alias-bar').style.display = 'none';\n"
"  document.getElementById('tx-area').value = (txt !== null) ? txt : '';\n"
"  openModal('md-text');\n"
"}\n"
"async function saveTextModal() {\n"
"  const content = document.getElementById('tx-area').value;\n"
"  await uploadWithProgress(txCtx.path, new Blob([content], {type:'text/plain'}), 1, 1);\n"
"  if (txCtx.isAppCfg) {\n"
"    const newAl = document.getElementById('tx-alias-name').value.trim();\n"
"    const newCmd = document.getElementById('tx-alias-cmd').value.trim();\n"
"    if (newAl && newCmd) {\n"
"      let raw = (await apiTextOpt('user/aliases.ini')) || ('# P4 Cyberdeck Command Aliases' + NL);\n"
"      const lines = raw.split(NL).filter(ln => {\n"
"        const t = ln.trim(); if(!t||t[0]==='#'||t[0]===';') return true;\n"
"        const k = (t.split('=')[0]||'').trim().replace(/^alias\\s+/,'');\n"
"        return k !== txCtx.origAlias && k !== newAl;\n"
"      });\n"
"      lines.push(newAl + ' = ' + newCmd);\n"
"      await uploadWithProgress('user/aliases.ini', new Blob([lines.join(NL).trim()+NL], {type:'text/plain'}), 1, 1);\n"
"    }\n"
"  }\n"
"  closeModal('md-text');\n"
"  toast('Saved /' + txCtx.path);\n"
"  await refreshAll();\n"
"}\n"
"document.addEventListener('keydown', (e) => {\n"
"  if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') {\n"
"    if (document.getElementById('md-text').style.display === 'flex') { e.preventDefault(); saveTextModal(); }\n"
"  }\n"
"});\n"
"\n"
"// ---------- 16x16 Icon (.ico) Pixel Editor ----------\n"
"let icoState = { path: '', px: new Uint8Array(256), color: 11, tool: 'draw', down: false };\n"
"function initIcoPaletteUI() {\n"
"  const g = document.getElementById('ic-pal'); g.innerHTML = '';\n"
"  for (let i=0; i<256; i++) {\n"
"    const d = document.createElement('div'); d.className = 'sw';\n"
"    if (i === 255) {\n"
"      d.style.background = 'repeating-conic-gradient(#283244 0% 25%, #141a24 0% 50%) 50% / 8px 8px';\n"
"      d.title = 'Transparent';\n"
"    } else {\n"
"      const c = PAL256[i]; d.style.background = 'rgb('+c[0]+','+c[1]+','+c[2]+')';\n"
"      d.title = 'Idx ' + i + ' (0x' + i.toString(16).toUpperCase().padStart(2,'0') + ')';\n"
"    }\n"
"    d.onclick = () => { icoState.color = i; icoSetTool(i===255?'erase':'draw'); updateIcoPalSel(); };\n"
"    g.appendChild(d);\n"
"  }\n"
"}\n"
"function updateIcoPalSel() {\n"
"  const ch = document.getElementById('ic-pal').children;\n"
"  for (let i=0;i<ch.length;i++) ch[i].classList.toggle('sel', i===icoState.color);\n"
"  const lbl = document.getElementById('ic-col-lbl');\n"
"  if (icoState.color === 255) lbl.textContent = 'TRANSPARENT';\n"
"  else {\n"
"    const c = PAL256[icoState.color];\n"
"    lbl.textContent = '#' + [c[0],c[1],c[2]].map(v=>v.toString(16).toUpperCase().padStart(2,'0')).join('') + ' (0x' + icoState.color.toString(16).toUpperCase().padStart(2,'0') + ')';\n"
"  }\n"
"}\n"
"function icoSetTool(t) {\n"
"  icoState.tool = t;\n"
"  if (t === 'erase') icoState.color = 255;\n"
"  else if (t === 'draw' && icoState.color === 255) icoState.color = 11;\n"
"  for (const k of ['draw','erase','pick']) document.getElementById('ic-t-'+k).className = (k===t)?'btn-c':'';\n"
"  updateIcoPalSel();\n"
"}\n"
"function icoClear() { icoState.px.fill(255); drawIcoEditor(); }\n"
"function drawIcoEditor() {\n"
"  const cv = document.getElementById('ic-cv'), ctx = cv.getContext('2d');\n"
"  const z = 20, grid = document.getElementById('ic-grid').checked;\n"
"  for (let y=0;y<16;y++) for (let x=0;x<16;x++) {\n"
"    const v = icoState.px[y*16+x];\n"
"    if (v === 255) {\n"
"      ctx.fillStyle='#151b26'; ctx.fillRect(x*z,y*z,z,z);\n"
"      ctx.fillStyle='#242e40'; ctx.fillRect(x*z+10,y*z,10,10); ctx.fillRect(x*z,y*z+10,10,10);\n"
"    } else {\n"
"      const c = PAL256[v]; ctx.fillStyle='rgb('+c[0]+','+c[1]+','+c[2]+')';\n"
"      ctx.fillRect(x*z,y*z,z,z);\n"
"    }\n"
"  }\n"
"  if (grid) {\n"
"    for(let i=1;i<16;i++){\n"
"      ctx.fillStyle = (i===8) ? '#607ba6' : '#324057';\n"
"      ctx.fillRect(i*z-1,0,1,320); ctx.fillRect(0,i*z-1,320,1);\n"
"    }\n"
"  }\n"
"  drawIconToCanvas(document.getElementById('ic-pv2'), icoState.px, 2, true);\n"
"  drawIconToCanvas(document.getElementById('ic-pv1'), icoState.px, 1, true);\n"
"}\n"
"async function openIcoEditor(iconKey, stem) {\n"
"  icoState.path = 'user/icons/' + iconKey + '.ico';\n"
"  let b = await apiBytesOpt(icoState.path);\n"
"  if (!b && stem && stem !== iconKey) b = await apiBytesOpt('user/icons/' + stem + '.ico');\n"
"  icoState.px = parseIcoBytes(b, iconKey);\n"
"  document.getElementById('ic-title').textContent = 'Icon Editor — /' + icoState.path;\n"
"  icoSetTool('draw');\n"
"  drawIcoEditor();\n"
"  openModal('md-ico');\n"
"}\n"
"async function importFileToIco(file) {\n"
"  if (file.name.toLowerCase().endsWith('.ico')) {\n"
"    const b = new Uint8Array(await file.arrayBuffer());\n"
"    icoState.px = parseIcoBytes(b, 'ico'); drawIcoEditor(); return;\n"
"  }\n"
"  const bmp = await createImageBitmap(file);\n"
"  const off = document.createElement('canvas'); off.width = 16; off.height = 16;\n"
"  const octx = off.getContext('2d'); octx.clearRect(0,0,16,16);\n"
"  octx.drawImage(bmp, 0, 0, 16, 16);\n"
"  const d = octx.getImageData(0,0,16,16).data;\n"
"  for(let i=0;i<256;i++){\n"
"    const a = d[i*4+3];\n"
"    icoState.px[i] = a < 96 ? 255 : nearestPalIdx(d[i*4], d[i*4+1], d[i*4+2], 254);\n"
"  }\n"
"  drawIcoEditor();\n"
"}\n"
"async function saveIcoModal() {\n"
"  let ext = false; for(const v of icoState.px) if(v!==255 && v>15) ext = true;\n"
"  let out = '';\n"
"  if (ext) {\n"
"    out = '#ICO8 16x16 (.. = transp, 00..FE = 8-bit palette index)' + NL;\n"
"    for(let r=0;r<16;r++){\n"
"      const row=[];\n"
"      for(let c=0;c<16;c++){ const v=icoState.px[r*16+c]; row.push(v===255?'..':v.toString(16).toUpperCase().padStart(2,'0')); }\n"
"      out += row.join(' ') + NL;\n"
"    }\n"
"  } else {\n"
"    out = '# 16x16 icon (. = transp, 0..F = base16 palette)' + NL;\n"
"    for(let r=0;r<16;r++){\n"
"      let ln='';\n"
"      for(let c=0;c<16;c++){ const v=icoState.px[r*16+c]; ln += (v===255?'.':v.toString(16).toUpperCase()); }\n"
"      out += ln + NL;\n"
"    }\n"
"  }\n"
"  await uploadWithProgress(icoState.path, new Blob([out], {type:'text/plain'}), 1, 1);\n"
"  closeModal('md-ico');\n"
"  toast('Saved icon /' + icoState.path);\n"
"  await refreshAll();\n"
"}\n",

"// ==================== TAB 2: IMAGES (/img) & CONVERTER ====================\n"
"let imgQueue = [], curImgObj = null, lastEncodedBmp = null;\n"
"async function renderImagesView() {\n"
"  document.getElementById('view-title').textContent = 'Images (/img)';\n"
"  document.getElementById('top-actions').innerHTML =\n"
"    (activeWallpaper ? \"<button onclick='clearWallpaper()'>Clear Wallpaper</button>\" : '') +\n"
"    \"<button class='btn-p' onclick=\\\"document.getElementById('hid-img').click()\\\">+ Import & Convert Image</button>\";\n"
"  const body = document.getElementById('view-body');\n"
"  body.innerHTML = \"<div class='dropzone' id='img-dz'><b>Drag & drop PNG / JPG / WebP / BMP here</b><br>Opens converter & compressor so any image fits Cyberdeck RAM cleanly</div><div class='grid' id='img-grid'>Loading...</div>\";\n"
"  bindDropZone(document.getElementById('img-dz'), (files) => startImgConvertQueue(files));\n"
"  const list = (await apiLs('img')).filter(e => !e.dir).sort((a,b)=>a.name.localeCompare(b.name));\n"
"  const grid = document.getElementById('img-grid');\n"
"  if (!list.length) { grid.innerHTML = '<div style=\"color:var(--mut)\">/img is empty. Drag & drop an image above to convert & upload!</div>'; return; }\n"
"  grid.innerHTML = '';\n"
"  for (const f of list) {\n"
"    const vfsPath = '/img/' + f.name;\n"
"    const isWp = activeWallpaper === vfsPath || activeWallpaper === ('/sdcard/img/' + f.name);\n"
"    const url = '/dl?f=' + encodeURIComponent('img/' + f.name) + '&t=' + f.size;\n"
"    const card = document.createElement('div'); card.className = 'card';\n"
"    card.innerHTML = \"<div class='thumb' style='cursor:pointer' onclick=\\\"previewImgModal('img/\" + escHtml(f.name) + \"')\\\"><img src='\" + url + \"' loading='lazy'></div>\" +\n"
"      \"<div class='meta'><h4>\" + escHtml(f.name) + \"</h4><div><span class='badge'>\" + fmtSize(f.size) + \"</span>\" +\n"
"      (isWp ? \"<span class='badge ok'>&#9733; ACTIVE WALLPAPER</span>\" : '') + \"</div></div>\" +\n"
"      \"<div class='acts'>\" +\n"
"      \"<button class='btn-c' onclick=\\\"setAsWallpaper('\" + escHtml(vfsPath) + \"')\\\">Wallpaper</button>\" +\n"
"      \"<button onclick=\\\"location.href='/dl?f=\" + encodeURIComponent('img/'+f.name) + \"'\\\">DL</button>\" +\n"
"      \"<button class='btn-d' onclick=\\\"deleteImg('\" + escHtml(f.name) + \"')\\\">Del</button></div>\";\n"
"    grid.appendChild(card);\n"
"  }\n"
"}\n"
"function previewImgModal(relPath) {\n"
"  document.getElementById('vi-title').textContent = '/' + relPath;\n"
"  document.getElementById('vi-img').src = '/dl?f=' + encodeURIComponent(relPath) + '&t=' + Date.now();\n"
"  document.getElementById('vi-wpbtn').onclick = () => { closeModal('md-viewimg'); setAsWallpaper('/' + relPath); };\n"
"  openModal('md-viewimg');\n"
"}\n"
"async function setAsWallpaper(vfsPath) {\n"
"  let txt = (await apiTextOpt('user/config.ini')) || '';\n"
"  const lines = txt ? txt.split(NL) : ['# P4 Cyberdeck User Configuration'];\n"
"  let found = false;\n"
"  for (let i=0;i<lines.length;i++) {\n"
"    const t = lines[i].trim();\n"
"    if (t && t[0]!=='#' && t[0]!==';') {\n"
"      const k = (t.split('=')[0]||'').trim().toLowerCase();\n"
"      if (k==='wallpaper' || k==='bg_image') {\n"
"        lines[i] = vfsPath ? ('wallpaper = ' + vfsPath) : '# wallpaper = ';\n"
"        found = true;\n"
"      }\n"
"    }\n"
"  }\n"
"  if (!found && vfsPath) lines.push('wallpaper = ' + vfsPath);\n"
"  await uploadWithProgress('user/config.ini', new Blob([lines.join(NL).trim()+NL], {type:'text/plain'}), 1, 1);\n"
"  toast(vfsPath ? ('Wallpaper set: ' + vfsPath) : 'Wallpaper cleared');\n"
"  await refreshAll();\n"
"}\n"
"async function clearWallpaper() { await setAsWallpaper(''); }\n"
"async function deleteImg(name) {\n"
"  if (!confirm('Delete /img/' + name + '?')) return;\n"
"  await fetch('/api/rm?p=' + encodeURIComponent('img/' + name), {method:'POST'});\n"
"  toast('Deleted ' + name);\n"
"  await refreshAll();\n"
"}\n"
"\n"
"function startImgConvertQueue(fileList) {\n"
"  const arr = Array.from(fileList).filter(f => f.type.startsWith('image/') || /\\.(bmp|png|jpg|jpeg|webp|gif)$/i.test(f.name));\n"
"  if (!arr.length) { toast('Drop image files (PNG, JPG, WebP, BMP)'); return; }\n"
"  imgQueue = arr;\n"
"  nextImgInQueue();\n"
"}\n"
"async function nextImgInQueue() {\n"
"  if (!imgQueue.length) { curImgObj = null; await refreshAll(); return; }\n"
"  const file = imgQueue.shift();\n"
"  const bmp = await createImageBitmap(file);\n"
"  curImgObj = { file, bmp };\n"
"  const stem = file.name.replace(/\\.[^.]+$/, '').replace(/[^a-zA-Z0-9._-]/g, '_') || 'wallpaper';\n"
"  document.getElementById('im-outname').value = stem + '.bmp';\n"
"  document.getElementById('im-src-info').textContent = 'Source: ' + file.name + ' (' + bmp.width + 'x' + bmp.height + ', ' + fmtSize(file.size) + ')';\n"
"  document.getElementById('im-q-lbl').textContent = imgQueue.length ? (imgQueue.length + ' more queued') : '';\n"
"  renderImgConvertPreview();\n"
"  openModal('md-img');\n"
"}\n"
"function buildAdaptivePal256() {\n"
"  const p = new Array(256); let idx = 0;\n"
"  // 6 x 7 x 6 = 252 perceptual RGB cube + 4 extra grays = 256\n"
"  for(let r=0;r<6;r++) for(let g=0;g<7;g++) for(let b=0;b<6;b++) {\n"
"    p[idx++] = [Math.round(r*255/5), Math.round(g*255/6), Math.round(b*255/5)];\n"
"  }\n"
"  p[252]=[18,18,18]; p[253]=[72,72,72]; p[254]=[160,160,160]; p[255]=[238,238,238];\n"
"  return p;\n"
"}\n"
"const ADAPT256 = buildAdaptivePal256();\n"
"function nearestAdaptIdx(r,g,b) {\n"
"  const ri = Math.max(0,Math.min(5,Math.round(r*5/255)));\n"
"  const gi = Math.max(0,Math.min(6,Math.round(g*6/255)));\n"
"  const bi = Math.max(0,Math.min(5,Math.round(b*5/255)));\n"
"  return ri*42 + gi*6 + bi;\n"
"}\n"
"function renderImgConvertPreview() {\n"
"  if (!curImgObj) return;\n"
"  const bmp = curImgObj.bmp;\n"
"  const preset = document.getElementById('im-preset').value;\n"
"  let tw = 480, th = 284;\n"
"  if (preset === 'auto') {\n"
"    const sc = Math.min(1, 640 / bmp.width, 480 / bmp.height);\n"
"    tw = Math.max(4, Math.round(bmp.width * sc) & ~3);\n"
"    th = Math.max(4, Math.round(bmp.height * sc));\n"
"  } else {\n"
"    const pts = preset.split('x'); tw = parseInt(pts[0],10); th = parseInt(pts[1],10);\n"
"  }\n"
"  const cv = document.getElementById('im-cv'); cv.width = tw; cv.height = th;\n"
"  const ctx = cv.getContext('2d');\n"
"  const nearest = document.getElementById('im-nearest').checked;\n"
"  ctx.imageSmoothingEnabled = !nearest;\n"
"  ctx.imageSmoothingQuality = 'high';\n"
"  ctx.fillStyle = '#070a10'; ctx.fillRect(0,0,tw,th);\n"
"  const fit = document.getElementById('im-fit').value;\n"
"  if (fit === 'stretch') {\n"
"    ctx.drawImage(bmp, 0, 0, tw, th);\n"
"  } else if (fit === 'contain') {\n"
"    const s = Math.min(tw/bmp.width, th/bmp.height);\n"
"    const dw = bmp.width*s, dh = bmp.height*s;\n"
"    ctx.drawImage(bmp, (tw-dw)/2, (th-dh)/2, dw, dh);\n"
"  } else {\n"
"    const s = Math.max(tw/bmp.width, th/bmp.height);\n"
"    const dw = bmp.width*s, dh = bmp.height*s;\n"
"    ctx.drawImage(bmp, (tw-dw)/2, (th-dh)/2, dw, dh);\n"
"  }\n"
"  const fmt = document.getElementById('im-fmt').value;\n"
"  const dither = document.getElementById('im-dither').checked;\n"
"  const imgData = ctx.getImageData(0,0,tw,th);\n"
"  const d = imgData.data;\n"
"  if (fmt === 'bmp24') {\n"
"    lastEncodedBmp = encodeBmp24(tw, th, d);\n"
"  } else {\n"
"    const pal = (fmt === 'bmp8_cyber') ? PAL256 : ADAPT256;\n"
"    const useFastAdapt = (fmt === 'bmp8_adapt');\n"
"    const idxBuf = new Uint8Array(tw * th);\n"
"    const errR = new Float32Array(tw * th), errG = new Float32Array(tw * th), errB = new Float32Array(tw * th);\n"
"    for (let y=0;y<th;y++) for (let x=0;x<tw;x++) {\n"
"      const p = y*tw+x, o = p*4;\n"
"      const r = Math.max(0,Math.min(255, Math.round(d[o] + errR[p])));\n"
"      const g = Math.max(0,Math.min(255, Math.round(d[o+1] + errG[p])));\n"
"      const b = Math.max(0,Math.min(255, Math.round(d[o+2] + errB[p])));\n"
"      const ci = useFastAdapt ? nearestAdaptIdx(r,g,b) : nearestPalIdx(r,g,b,255);\n"
"      idxBuf[p] = ci;\n"
"      const c = pal[ci];\n"
"      d[o]=c[0]; d[o+1]=c[1]; d[o+2]=c[2]; d[o+3]=255;\n"
"      if (dither) {\n"
"        const er = r-c[0], eg = g-c[1], eb = b-c[2];\n"
"        if (x+1<tw){ errR[p+1]+=er*7/16; errG[p+1]+=eg*7/16; errB[p+1]+=eb*7/16; }\n"
"        if (y+1<th){\n"
"          if(x>0){ errR[p+tw-1]+=er*3/16; errG[p+tw-1]+=eg*3/16; errB[p+tw-1]+=eb*3/16; }\n"
"          errR[p+tw]+=er*5/16; errG[p+tw]+=eg*5/16; errB[p+tw]+=eb*5/16;\n"
"          if(x+1<tw){ errR[p+tw+1]+=er*1/16; errG[p+tw+1]+=eg*1/16; errB[p+tw+1]+=eb*1/16; }\n"
"        }\n"
"      }\n"
"    }\n"
"    ctx.putImageData(imgData, 0, 0);\n"
"    lastEncodedBmp = encodeBmp8(tw, th, idxBuf, pal);\n"
"  }\n"
"  const peakKb = Math.round((lastEncodedBmp.length + tw*th*3 + 817920) / 1024);\n"
"  const badge = document.getElementById('im-ram-badge');\n"
"  badge.textContent = 'Output: ' + fmtSize(lastEncodedBmp.length) + ' (' + tw + 'x' + th + ') | Peak P4 PSRAM: ' + (peakKb/1024).toFixed(2) + ' MB — Safe OK';\n"
"}\n"
"function encodeBmp8(w, h, idxBuf, pal) {\n"
"  const stride = (w + 3) & ~3, imgSz = stride * h, off = 54 + 1024, total = off + imgSz;\n"
"  const out = new Uint8Array(total), dv = new DataView(out.buffer);\n"
"  out[0]=0x42; out[1]=0x4D;\n"
"  dv.setUint32(2, total, true); dv.setUint32(10, off, true); dv.setUint32(14, 40, true);\n"
"  dv.setInt32(18, w, true); dv.setInt32(22, h, true); dv.setUint16(26, 1, true); dv.setUint16(28, 8, true);\n"
"  dv.setUint32(34, imgSz, true); dv.setUint32(46, 256, true);\n"
"  for(let i=0;i<256;i++){ const c=pal[i]; out[54+i*4]=c[2]; out[55+i*4]=c[1]; out[56+i*4]=c[0]; out[57+i*4]=0; }\n"
"  for(let y=0;y<h;y++){\n"
"    const sy = h - 1 - y, dstRow = off + y * stride, srcRow = sy * w;\n"
"    for(let x=0;x<w;x++) out[dstRow + x] = idxBuf[srcRow + x];\n"
"  }\n"
"  return out;\n"
"}\n"
"function encodeBmp24(w, h, rgba) {\n"
"  const stride = (w * 3 + 3) & ~3, imgSz = stride * h, off = 54, total = off + imgSz;\n"
"  const out = new Uint8Array(total), dv = new DataView(out.buffer);\n"
"  out[0]=0x42; out[1]=0x4D;\n"
"  dv.setUint32(2, total, true); dv.setUint32(10, off, true); dv.setUint32(14, 40, true);\n"
"  dv.setInt32(18, w, true); dv.setInt32(22, h, true); dv.setUint16(26, 1, true); dv.setUint16(28, 24, true);\n"
"  dv.setUint32(34, imgSz, true);\n"
"  for(let y=0;y<h;y++){\n"
"    const sy = h - 1 - y, dstRow = off + y * stride;\n"
"    for(let x=0;x<w;x++){ const so=(sy*w+x)*4, doff=dstRow+x*3; out[doff]=rgba[so+2]; out[doff+1]=rgba[so+1]; out[doff+2]=rgba[so]; }\n"
"  }\n"
"  return out;\n"
"}\n"
"async function confirmImgConvertUpload() {\n"
"  if (!lastEncodedBmp) return;\n"
"  let name = document.getElementById('im-outname').value.trim() || 'image.bmp';\n"
"  if (!/\\.bmp$/i.test(name)) name = name.replace(/\\.[^.]+$/, '') + '.bmp';\n"
"  const setWp = document.getElementById('im-setwp').checked;\n"
"  closeModal('md-img');\n"
"  await uploadWithProgress('img/' + name, new Blob([lastEncodedBmp], {type:'image/bmp'}), 1, 1);\n"
"  if (setWp) await setAsWallpaper('/img/' + name);\n"
"  else toast('Saved /img/' + name);\n"
"  await nextImgInQueue();\n"
"}\n",

"// ==================== TAB 3: FILES (File Manager) ====================\n"
"const TEXT_EXTS = new Set(['ini','txt','cfg','ico','md','json','csv','log','sh','rs','c','h','toml','yaml','yml','xml','html','js','css','py']);\n"
"const IMG_EXTS  = new Set(['bmp','png','jpg','jpeg','gif','webp','svg']);\n"
"function extOf(name){ const i=name.lastIndexOf('.'); return i>0 ? name.slice(i+1).toLowerCase() : ''; }\n"
"function joinRel(dir, name){ return dir ? (dir + '/' + name) : name; }\n"
"\n"
"async function renderFilesView() {\n"
"  document.getElementById('view-title').textContent = 'Files (/' + curDir + ')';\n"
"  document.getElementById('top-actions').innerHTML =\n"
"    \"<button onclick='promptNewFolder()'>+ Folder</button>\" +\n"
"    \"<button onclick='promptNewTextFile()'>+ Text File</button>\" +\n"
"    \"<button class='btn-p' onclick=\\\"document.getElementById('hid-files').click()\\\">+ Upload Files</button>\";\n"
"  const body = document.getElementById('view-body');\n"
"  const parts = curDir ? curDir.split('/') : [];\n"
"  let crumbHtml = \"<span class='crumb' data-dir=''>microSD /</span>\";\n"
"  let acc = '';\n"
"  for (const p of parts) {\n"
"    acc = acc ? (acc + '/' + p) : p;\n"
"    crumbHtml += \"<span>/</span><span class='crumb' data-dir='\" + escHtml(acc) + \"'>\" + escHtml(p) + \"</span>\";\n"
"  }\n"
"  const jumps = [['/',''],['apps','apps'],['img','img'],['user','user'],['.config','user/.config'],['icons','user/icons']];\n"
"  let pillHtml = jumps.map(([l,d]) => \"<span class='pill' onclick=\\\"navDir('\"+d+\"')\\\">\"+l+\"</span>\").join('');\n"
"  body.innerHTML =\n"
"    \"<div class='crumbs' id='f-crumbs'>\" + crumbHtml + \"</div>\" +\n"
"    \"<div class='pills'>\" + pillHtml + \"</div>\" +\n"
"    \"<div class='dropzone' id='f-dz' style='padding:11px;margin-bottom:12px'>Drag & drop files from computer to upload into <b>/\" + escHtml(curDir) + \"</b>, or drag rows onto folders to move</div>\" +\n"
"    \"<table><thead><tr><th>Name</th><th style='width:100px'>Size</th><th style='width:230px'>Actions</th></tr></thead><tbody id='f-tbody'><tr><td colspan='3'>Loading...</td></tr></tbody></table>\";\n"
"\n"
"  bindDropZone(document.getElementById('f-dz'), (files) => uploadFilesToCurDir(files));\n"
"  for (const cr of document.querySelectorAll('#f-crumbs .crumb')) {\n"
"    const targetDir = cr.getAttribute('data-dir');\n"
"    cr.onclick = () => navDir(targetDir);\n"
"    bindMoveDropTarget(cr, targetDir);\n"
"  }\n"
"  const items = await apiLs(curDir);\n"
"  items.sort((a,b) => (a.dir===b.dir) ? a.name.localeCompare(b.name) : (a.dir?-1:1));\n"
"  const tb = document.getElementById('f-tbody'); tb.innerHTML = '';\n"
"  if (curDir) {\n"
"    const parentDir = parts.slice(0,-1).join('/');\n"
"    const trUp = document.createElement('tr');\n"
"    trUp.innerHTML = \"<td colspan='3'><span class='fname dir'>&#128193; .. (Parent directory)</span></td>\";\n"
"    trUp.querySelector('.fname').onclick = () => navDir(parentDir);\n"
"    bindMoveDropTarget(trUp, parentDir);\n"
"    tb.appendChild(trUp);\n"
"  }\n"
"  if (!items.length && !curDir) {\n"
"    tb.innerHTML = \"<tr><td colspan='3' style='color:var(--mut)'>Empty directory</td></tr>\";\n"
"    return;\n"
"  }\n"
"  for (const it of items) {\n"
"    const rel = joinRel(curDir, it.name);\n"
"    const ext = extOf(it.name);\n"
"    const isTxt = !it.dir && (TEXT_EXTS.has(ext) || it.size < 65536 && !IMG_EXTS.has(ext) && ext !== 'elf' && ext !== 'wad' && ext !== 'mp3' && ext !== 'wav');\n"
"    const isImg = !it.dir && IMG_EXTS.has(ext);\n"
"    const tr = document.createElement('tr');\n"
"    tr.draggable = true;\n"
"    tr.ondragstart = (e) => { e.dataTransfer.setData('text/cyberdeck-path', rel); e.dataTransfer.effectAllowed = 'move'; };\n"
"    const icon = it.dir ? '&#128193;' : (isImg ? '&#128444;' : (ext==='elf' ? '&#9889;' : '&#128196;'));\n"
"    tr.innerHTML =\n"
"      \"<td><span class='fname \" + (it.dir?'dir':'') + \"'>\" + icon + ' ' + escHtml(it.name) + \"</span></td>\" +\n"
"      \"<td style='color:var(--mut)'>\" + (it.dir ? 'DIR' : fmtSize(it.size)) + \"</td>\" +\n"
"      \"<td style='display:flex;gap:5px'>\" +\n"
"      (isTxt ? \"<button class=' act-ed'>Edit</button>\" : '') +\n"
"      (isImg ? \"<button class=' act-vw'>View</button>\" : '') +\n"
"      \"<button class='act-rn'>Rename</button>\" +\n"
"      (!it.dir ? \"<button class='act-dl'>DL</button>\" : '') +\n"
"      \"<button class='btn-d act-rm'>Del</button></td>\";\n"
"    const fnEl = tr.querySelector('.fname');\n"
"    if (it.dir) {\n"
"      fnEl.onclick = () => navDir(rel);\n"
"      bindMoveDropTarget(tr, rel);\n"
"    } else if (ext === 'ico') {\n"
"      fnEl.onclick = () => openTextEditor(rel);\n"
"    } else if (isTxt) {\n"
"      fnEl.onclick = () => openTextEditor(rel);\n"
"    } else if (isImg) {\n"
"      fnEl.onclick = () => previewImgModal(rel);\n"
"    } else {\n"
"      fnEl.onclick = () => { location.href = '/dl?f=' + encodeURIComponent(rel); };\n"
"    }\n"
"    if (tr.querySelector('.act-ed')) tr.querySelector('.act-ed').onclick = () => openTextEditor(rel);\n"
"    if (tr.querySelector('.act-vw')) tr.querySelector('.act-vw').onclick = () => previewImgModal(rel);\n"
"    if (tr.querySelector('.act-dl')) tr.querySelector('.act-dl').onclick = () => { location.href = '/dl?f=' + encodeURIComponent(rel); };\n"
"    tr.querySelector('.act-rn').onclick = () => renameItem(rel, it.name);\n"
"    tr.querySelector('.act-rm').onclick = () => deleteItem(rel, it.dir);\n"
"    tb.appendChild(tr);\n"
"  }\n"
"}\n"
"function navDir(d){ curDir = d; renderFilesView(); }\n"
"async function promptNewFolder() {\n"
"  const name = prompt('New folder name in /' + curDir + ':');\n"
"  if (!name || !name.trim()) return;\n"
"  const rel = joinRel(curDir, name.trim());\n"
"  await fetch('/api/mkdir?p=' + encodeURIComponent(rel), {method:'POST'});\n"
"  toast('Created /' + rel);\n"
"  await renderFilesView();\n"
"}\n"
"async function promptNewTextFile() {\n"
"  const name = prompt('New file name in /' + curDir + ' (e.g. notes.txt):');\n"
"  if (!name || !name.trim()) return;\n"
"  await openTextEditor(joinRel(curDir, name.trim()));\n"
"}\n"
"async function renameItem(rel, oldName) {\n"
"  const next = prompt('Rename / move:', oldName);\n"
"  if (!next || !next.trim() || next.trim() === oldName) return;\n"
"  const dst = next.includes('/') ? next.replace(/^\\/+/, '') : joinRel(curDir, next.trim());\n"
"  const r = await fetch('/api/mv?src=' + encodeURIComponent(rel) + '&dst=' + encodeURIComponent(dst), {method:'POST'});\n"
"  if (r.ok) { toast('Renamed to ' + dst); await refreshAll(); }\n"
"  else toast('Rename failed');\n"
"}\n"
"async function deleteItem(rel, isDir) {\n"
"  if (!confirm('Delete ' + (isDir ? 'folder ' : 'file ') + '/' + rel + '?')) return;\n"
"  const r = await fetch('/api/rm?p=' + encodeURIComponent(rel), {method:'POST'});\n"
"  if (r.ok) { toast('Deleted /' + rel); await refreshAll(); }\n"
"  else toast('Delete failed');\n"
"}\n"
"async function uploadFilesToCurDir(fileList) {\n"
"  const arr = Array.from(fileList);\n"
"  if (!arr.length) return;\n"
"  for (let i=0; i<arr.length; i++) {\n"
"    await uploadWithProgress(joinRel(curDir, arr[i].name), arr[i], i+1, arr.length);\n"
"  }\n"
"  toast('Uploaded ' + arr.length + ' file(s)');\n"
"  await refreshAll();\n"
"}\n",

"// ---------- Drag & Drop Helpers & Event Wiring ----------\n"
"function bindDropZone(el, onFiles) {\n"
"  el.addEventListener('dragover', (e) => {\n"
"    if (e.dataTransfer.types.includes('text/cyberdeck-path')) return;\n"
"    e.preventDefault(); e.stopPropagation(); el.classList.add('over');\n"
"  });\n"
"  el.addEventListener('dragleave', () => el.classList.remove('over'));\n"
"  el.addEventListener('drop', (e) => {\n"
"    if (e.dataTransfer.types.includes('text/cyberdeck-path')) return;\n"
"    e.preventDefault(); e.stopPropagation(); el.classList.remove('over');\n"
"    if (e.dataTransfer.files && e.dataTransfer.files.length) onFiles(e.dataTransfer.files);\n"
"  });\n"
"}\n"
"function bindMoveDropTarget(el, targetDir) {\n"
"  el.addEventListener('dragover', (e) => {\n"
"    if (!e.dataTransfer.types.includes('text/cyberdeck-path')) return;\n"
"    e.preventDefault(); e.stopPropagation(); el.classList.add('over');\n"
"  });\n"
"  el.addEventListener('dragleave', () => el.classList.remove('over'));\n"
"  el.addEventListener('drop', async (e) => {\n"
"    const src = e.dataTransfer.getData('text/cyberdeck-path');\n"
"    el.classList.remove('over');\n"
"    if (!src) return;\n"
"    e.preventDefault(); e.stopPropagation();\n"
"    const base = src.split('/').pop();\n"
"    const dst = joinRel(targetDir, base);\n"
"    if (dst === src || dst.startsWith(src + '/')) return;\n"
"    const r = await fetch('/api/mv?src=' + encodeURIComponent(src) + '&dst=' + encodeURIComponent(dst), {method:'POST'});\n"
"    if (r.ok) { toast('Moved to /' + dst); await refreshAll(); }\n"
"    else toast('Move failed');\n"
"  });\n"
"}\n"
"\n"
"function switchTab(t) {\n"
"  curTab = t;\n"
"  for (const k of ['apps','images','files','config']) document.getElementById('nav-'+k).classList.toggle('act', k===t);\n"
"  refreshViewOnly();\n"
"}\n"
"async function refreshViewOnly() {\n"
"  if (curTab === 'apps') await renderAppsView();\n"
"  else if (curTab === 'images') await renderImagesView();\n"
"  else if (curTab === 'config') await renderConfigView();\n"
"  else await renderFilesView();\n"
"}\n"
"async function refreshAll() {\n"
"  await loadSystemMeta();\n"
"  await refreshViewOnly();\n"
"}\n"
"\n"
"// Wire hidden file inputs & icon canvas interactions\n"
"document.getElementById('hid-elf').onchange = (e) => { if(e.target.files.length) uploadElfBatch(e.target.files); e.target.value=''; };\n"
"document.getElementById('hid-img').onchange = (e) => { if(e.target.files.length) startImgConvertQueue(e.target.files); e.target.value=''; };\n"
"document.getElementById('hid-files').onchange = (e) => { if(e.target.files.length) uploadFilesToCurDir(e.target.files); e.target.value=''; };\n"
"document.getElementById('hid-ico-imp').onchange = (e) => { if(e.target.files[0]) importFileToIco(e.target.files[0]); e.target.value=''; };\n"
"bindDropZone(document.getElementById('md-ico'), (files) => { if(files[0]) importFileToIco(files[0]); });\n"
"// ---- Config & Theme editor (/user/config.ini) ----\n"
"const CFG_COLORS = [['bg','#070A10','Background'],['fg','#E0E8F0','Foreground'],['mid','#6B7694','Muted'],['surface','#111722','Surface / bars'],['border','#232D42','Border'],['accent','#285577','Accent'],['info','#29ADFF','Info'],['success','#00F59B','Success'],['warning','#FFB800','Warning'],['error','#FF3358','Error']];\n"
"const CFG_PRESETS = {\n"
"  'Cyberdeck': {bg:'#070A10',fg:'#E0E8F0',mid:'#6B7694',surface:'#111722',border:'#232D42',accent:'#285577',info:'#29ADFF',success:'#00F59B',warning:'#FFB800',error:'#FF3358'},\n"
"  'Amber': {bg:'#0C0800',fg:'#FFB000',mid:'#8A6A20',surface:'#1A1205',border:'#3A2A0A',accent:'#5A3E00',info:'#FFC94D',success:'#C8E06A',warning:'#FFD24D',error:'#FF5A36'},\n"
"  'Green CRT': {bg:'#020A04',fg:'#33FF66',mid:'#1F8A3A',surface:'#06160A',border:'#0F3318',accent:'#0F4A20',info:'#66FFCC',success:'#33FF66',warning:'#CCFF33',error:'#FF4D4D'},\n"
"  'Nord': {bg:'#2E3440',fg:'#ECEFF4',mid:'#7B88A1',surface:'#3B4252',border:'#4C566A',accent:'#5E81AC',info:'#88C0D0',success:'#A3BE8C',warning:'#EBCB8B',error:'#BF616A'},\n"
"  'Mono': {bg:'#000000',fg:'#E6E6E6',mid:'#808080',surface:'#141414',border:'#333333',accent:'#444444',info:'#BFBFBF',success:'#FFFFFF',warning:'#D9D9D9',error:'#A6A6A6'}\n"
"};\n"
"const CFG_DEFAULTS = {volume:'75',brightness:'100',bat_full_mv:'4107',bat_percent:'false',wallpaper:'',font:'default',font_size:'12',font_antialiasing:'smooth',l4_pin:'3',r4_pin:'4',l4:'a',r4:'Enter'};\n"
"const CFG_KEYS = ['volume','brightness','bat_full_mv','bat_percent','wallpaper','font','font_size','font_antialiasing','l4_pin','r4_pin','l4','r4'];\n"
"let cfgRaw = '';\n"
"function cfgStripCr(s){ return s.split(String.fromCharCode(13)).join(''); }\n"
"function cfgHexOk(s){ return /^#[0-9a-fA-F]{6}$/.test(s || ''); }\n"
"function cfgParse(txt){\n"
"  const m = {};\n"
"  for (const ln of cfgStripCr(txt).split(NL)) {\n"
"    const t = ln.trim();\n"
"    if (!t || t[0]==='#' || t[0]===';') continue;\n"
"    const i = t.indexOf('='); if (i <= 0) continue;\n"
"    const k = t.slice(0,i).trim().toLowerCase();\n"
"    let v = t.slice(i+1).trim();\n"
"    for (const mk of [' #',' ;']) { const h = v.indexOf(mk); if (h >= 0) v = v.slice(0,h).trim(); }\n"
"    const q0 = v[0];\n"
"    if (v.length >= 2 && q0 === v[v.length-1] && (q0 === String.fromCharCode(34) || q0 === String.fromCharCode(39))) v = v.slice(1,-1);\n"
"    m[k] = v;\n"
"  }\n"
"  return m;\n"
"}\n"
"function cfgSerialize(raw, vals){\n"
"  const out = [], done = {};\n"
"  for (const ln of cfgStripCr(raw).split(NL)) {\n"
"    const t = ln.trim();\n"
"    const i = t.indexOf('=');\n"
"    if (t && t[0]!=='#' && t[0]!==';' && i > 0) {\n"
"      const k = t.slice(0,i).trim().toLowerCase();\n"
"      if (k in vals) { if (!done[k]) { done[k] = true; out.push(k + ' = ' + vals[k]); } continue; }\n"
"    }\n"
"    out.push(ln);\n"
"  }\n"
"  while (out.length && out[out.length-1].trim() === '') out.pop();\n"
"  const missing = Object.keys(vals).filter(k => !done[k] && vals[k] !== '');\n"
"  if (missing.length) { out.push(''); out.push('# Added by Web Studio'); for (const k of missing) out.push(k + ' = ' + vals[k]); }\n"
"  return out.join(NL) + NL;\n"
"}\n"
"function cfgVal(k){\n"
"  const el = document.getElementById('cf-' + k);\n"
"  if (!el) return null;\n"
"  return el.type === 'checkbox' ? (el.checked ? 'true' : 'false') : el.value.trim();\n"
"}\n"
"function cfgRow(label, inner){ return '<div class=\"cf-row\"><span>' + label + '</span>' + inner + '</div>'; }\n"
"function cfgInput(id, v, attrs){ return '<input id=\"cf-' + id + '\" value=\"' + escHtml(v[id] || '') + '\" ' + (attrs || '') + '>'; }\n"
"function cfgRange(id, v, mn, mx){ return '<input type=\"range\" id=\"cf-' + id + '\" min=\"' + mn + '\" max=\"' + mx + '\" value=\"' + escHtml(v[id]) + '\"><b id=\"cf-' + id + '-v\">' + escHtml(v[id]) + '</b>'; }\n"
"function cfgSelect(id, opts, cur){ return '<select id=\"cf-' + id + '\">' + opts.map(o => '<option' + (o === cur ? ' selected' : '') + '>' + escHtml(o) + '</option>').join('') + '</select>'; }\n"
"function cfgDatalist(id, list){ return '<datalist id=\"cf-' + id + '-dl\">' + list.map(o => '<option value=\"' + escHtml(o) + '\">').join('') + '</datalist>'; }\n"
"async function renderConfigView(){\n"
"  document.getElementById('view-title').textContent = 'Config & Theme (/user/config.ini)';\n"
"  document.getElementById('top-actions').innerHTML = '<button id=\"cf-raw\">Raw config.ini</button><button id=\"cf-reload\">&#8635; Reload</button><button class=\"btn-p\" id=\"cf-save\">Save &amp; Apply</button>';\n"
"  const body = document.getElementById('view-body');\n"
"  body.innerHTML = 'Loading...';\n"
"  cfgRaw = (await apiTextOpt('user/config.ini')) || '';\n"
"  const v = Object.assign({}, CFG_DEFAULTS, cfgParse(cfgRaw));\n"
"  for (const [k, d] of CFG_COLORS) { if (!cfgHexOk(v[k])) v[k] = d; v[k] = v[k].toUpperCase(); }\n"
"  const fonts = ['default'].concat((await apiLs('user/fonts')).filter(e => !e.dir && ['.ttf','.otf'].some(x => e.name.toLowerCase().endsWith(x))).map(e => e.name));\n"
"  const imgs = (await apiLs('img')).filter(e => !e.dir && ['.bmp','.png'].some(x => e.name.toLowerCase().endsWith(x))).map(e => '/img/' + e.name);\n"
"  const aa = ['smooth','sharp','mono'];\n"
"  const colorsHtml = CFG_COLORS.map(([k, d, label]) =>\n"
"    '<div class=\"cf-col\"><input type=\"color\" id=\"cf-' + k + '-pk\" value=\"' + v[k] + '\">' +\n"
"    '<input class=\"cf-hex\" id=\"cf-' + k + '\" value=\"' + v[k] + '\" maxlength=\"7\">' +\n"
"    '<span>' + label + ' <i>' + k + '</i></span></div>').join('');\n"
"  const presetsHtml = Object.keys(CFG_PRESETS).map(n => '<button class=\"cf-preset\" data-p=\"' + escHtml(n) + '\">' + escHtml(n) + '</button>').join('');\n"
"  body.innerHTML =\n"
"    '<div class=\"cf-grid\">' +\n"
"    '<div class=\"card\"><h3>System &amp; Display</h3>' +\n"
"      cfgRow('Volume', cfgRange('volume', v, 0, 100)) +\n"
"      cfgRow('Brightness', cfgRange('brightness', v, 10, 100)) +\n"
"      cfgRow('Wallpaper', cfgInput('wallpaper', v, 'list=\"cf-wallpaper-dl\" placeholder=\"(none)\"') + cfgDatalist('wallpaper', imgs)) +\n"
"    '</div>' +\n"
"    '<div class=\"card\"><h3>Font</h3>' +\n"
"      cfgRow('Font', cfgInput('font', v, 'list=\"cf-font-dl\"') + cfgDatalist('font', fonts)) +\n"
"      cfgRow('Size (7..14)', cfgRange('font_size', v, 7, 14)) +\n"
"      cfgRow('Antialiasing', cfgSelect('font_antialiasing', aa, aa.includes(v.font_antialiasing) ? v.font_antialiasing : 'smooth')) +\n"
"    '</div>' +\n"
"    '<div class=\"card\"><h3>Battery</h3>' +\n"
"      cfgRow('Full-scale mV', cfgInput('bat_full_mv', v, 'type=\"number\" min=\"2000\" max=\"5000\"')) +\n"
"      cfgRow('Show % on icon', '<input type=\"checkbox\" id=\"cf-bat_percent\"' + (['true','1','on','yes'].includes(String(v.bat_percent).toLowerCase()) ? ' checked' : '') + '>') +\n"
"    '</div>' +\n"
"    '<div class=\"card\"><h3>Rear Buttons</h3>' +\n"
"      cfgRow('L4 GPIO', cfgInput('l4_pin', v, 'type=\"number\" min=\"0\" max=\"54\"')) +\n"
"      cfgRow('L4 key', cfgInput('l4', v, 'placeholder=\"a, Enter, Ctrl+C, none\"')) +\n"
"      cfgRow('R4 GPIO', cfgInput('r4_pin', v, 'type=\"number\" min=\"0\" max=\"54\"')) +\n"
"      cfgRow('R4 key', cfgInput('r4', v, 'placeholder=\"a, Enter, Ctrl+C, none\"')) +\n"
"    '</div>' +\n"
"    '<div class=\"card\" style=\"grid-column:1/-1\"><h3>Theme Colors</h3>' +\n"
"      '<div style=\"display:flex;gap:6px;flex-wrap:wrap;align-items:center\"><span style=\"color:var(--mut)\">Presets:</span>' + presetsHtml + '</div>' +\n"
"      '<div class=\"row2\"><div class=\"col\"><div class=\"cf-colors\">' + colorsHtml + '</div></div>' +\n"
"      '<div class=\"col\"><div class=\"cf-prev\" id=\"cf-prev\"></div></div></div>' +\n"
"    '</div></div>';\n"
"  for (const k of ['volume','brightness','font_size']) {\n"
"    const r = document.getElementById('cf-' + k), lb = document.getElementById('cf-' + k + '-v');\n"
"    r.oninput = () => { lb.textContent = r.value; };\n"
"  }\n"
"  for (const [k] of CFG_COLORS) {\n"
"    const pk = document.getElementById('cf-' + k + '-pk'), hx = document.getElementById('cf-' + k);\n"
"    pk.oninput = () => { hx.value = pk.value.toUpperCase(); hx.classList.remove('bad'); cfgPreview(); };\n"
"    hx.oninput = () => { const ok = cfgHexOk(hx.value); hx.classList.toggle('bad', !ok); if (ok) pk.value = hx.value.toLowerCase(); cfgPreview(); };\n"
"  }\n"
"  for (const b of document.querySelectorAll('.cf-preset')) {\n"
"    b.onclick = () => {\n"
"      const p = CFG_PRESETS[b.getAttribute('data-p')];\n"
"      for (const [k] of CFG_COLORS) { document.getElementById('cf-' + k).value = p[k]; document.getElementById('cf-' + k + '-pk').value = p[k].toLowerCase(); document.getElementById('cf-' + k).classList.remove('bad'); }\n"
"      cfgPreview();\n"
"    };\n"
"  }\n"
"  document.getElementById('cf-save').onclick = saveConfigView;\n"
"  document.getElementById('cf-reload').onclick = renderConfigView;\n"
"  document.getElementById('cf-raw').onclick = () => openTextEditor('user/config.ini');\n"
"  cfgPreview();\n"
"}\n"
"function cfgPreview(){\n"
"  const el = document.getElementById('cf-prev'); if (!el) return;\n"
"  const c = {};\n"
"  for (const [k, d] of CFG_COLORS) { const x = cfgVal(k); c[k] = cfgHexOk(x) ? x : d; }\n"
"  const sp = (col, txt) => '<span style=\"color:' + col + '\">' + txt + '</span>';\n"
"  el.style.background = c.bg; el.style.borderColor = c.border;\n"
"  el.innerHTML =\n"
"    '<div style=\"background:' + c.surface + ';border-bottom:1px solid ' + c.border + ';display:flex\">' +\n"
"      '<span style=\"background:' + c.accent + ';color:' + c.fg + ';padding:3px 12px\">term</span>' + '<span style=\"color:' + c.mid + ';padding:3px 12px\">vim</span></div>' +\n"
"    '<div style=\"padding:8px 10px;line-height:1.6\">' +\n"
"      '<div>' + sp(c.mid, '/user&gt;') + ' ' + sp(c.info, 'ls') + ' ' + sp(c.fg, '-la') + '</div>' +\n"
"      '<div>' + sp(c.fg, 'config.ini  fonts/  icons/') + '</div>' +\n"
"      '<div>' + sp(c.success, 'OK: saved') + '</div>' +\n"
"      '<div>' + sp(c.warning, 'WARN: low battery') + '</div>' +\n"
"      '<div>' + sp(c.error, 'ERR: not found') + '</div>' +\n"
"      '<div>' + sp(c.mid, '/user&gt;') + ' ' + sp(c.fg, 'cu') + '<span style=\"border-left:2px solid ' + c.fg + '\"></span>' + sp(c.mid, 'rl') + '</div>' +\n"
"    '</div>' +\n"
"    '<div style=\"background:' + c.surface + ';border-top:1px solid ' + c.border + ';padding:3px 10px;text-align:right\">' + sp(c.info, 'wifi') + ' ' + sp(c.success, '[96]') + '</div>';\n"
"}\n"
"async function saveConfigView(){\n"
"  const vals = {};\n"
"  for (const k of CFG_KEYS) { const x = cfgVal(k); if (x !== null) vals[k] = x; }\n"
"  for (const [k] of CFG_COLORS) {\n"
"    const x = cfgVal(k);\n"
"    if (!cfgHexOk(x)) { toast('Invalid color: ' + k); return; }\n"
"    vals[k] = x.toUpperCase();\n"
"  }\n"
"  if (!vals.font) vals.font = 'default';\n"
"  const latest = await apiTextOpt('user/config.ini');\n"
"  if (latest !== null) cfgRaw = latest;\n"
"  const txt = cfgSerialize(cfgRaw, vals);\n"
"  try {\n"
"    await uploadWithProgress('user/config.ini', new Blob([txt], {type:'text/plain'}), 1, 1);\n"
"    cfgRaw = txt;\n"
"    toast('Saved - applied on device');\n"
"  } catch (e) { toast('Save failed: ' + e.message); }\n"
"}\n"
"\n"
"(() => {\n"
"  initIcoPaletteUI();\n"
"  const cv = document.getElementById('ic-cv');\n"
"  const paintAt = (e) => {\n"
"    const rect = cv.getBoundingClientRect();\n"
"    const x = Math.floor((e.clientX - rect.left) * 16 / rect.width);\n"
"    const y = Math.floor((e.clientY - rect.top) * 16 / rect.height);\n"
"    if (x < 0 || x >= 16 || y < 0 || y >= 16) return;\n"
"    if (icoState.tool === 'pick') {\n"
"      icoState.color = icoState.px[y*16+x];\n"
"      icoSetTool(icoState.color===255 ? 'erase' : 'draw');\n"
"      return;\n"
"    }\n"
"    icoState.px[y*16+x] = icoState.color;\n"
"    drawIcoEditor();\n"
"  };\n"
"  cv.onpointerdown = (e) => { icoState.down = true; cv.setPointerCapture(e.pointerId); paintAt(e); };\n"
"  cv.onpointermove = (e) => { if (icoState.down && icoState.tool !== 'pick') paintAt(e); };\n"
"  cv.onpointerup = () => { icoState.down = false; };\n"
"  refreshAll();\n"
"})();\n"
"</script></body></html>"
};

static esp_err_t handle_index(httpd_req_t *req) {
    if (!sdcard_is_mounted()) {
        char info[64];
        sdcard_mount(info, sizeof(info));
    }
    ensure_base_dirs();

    httpd_resp_set_type(req, "text/html; charset=utf-8");
    httpd_resp_set_hdr(req, "Cache-Control", "no-store");
    for (size_t i = 0; i < sizeof(WEB_UI_CHUNKS) / sizeof(WEB_UI_CHUNKS[0]); i++) {
        if (httpd_resp_sendstr_chunk(req, WEB_UI_CHUNKS[i]) != ESP_OK) {
            return ESP_FAIL;
        }
    }
    return httpd_resp_sendstr_chunk(req, NULL);
}

int sdcard_httpd_start(void) {
    if (s_httpd != NULL) return 0;

    httpd_config_t cfg = HTTPD_DEFAULT_CONFIG();
    cfg.stack_size = 8192;
    cfg.max_uri_handlers = 14;
    cfg.lru_purge_enable = true;

    if (httpd_start(&s_httpd, &cfg) != ESP_OK) {
        ESP_LOGE(TAG, "Failed to start HTTP server");
        return -1;
    }

    const httpd_uri_t uris[] = {
        { .uri = "/",           .method = HTTP_GET,  .handler = handle_index },
        { .uri = "/api/status", .method = HTTP_GET,  .handler = handle_api_status },
        { .uri = "/api/ls",     .method = HTTP_GET,  .handler = handle_api_ls },
        { .uri = "/api/mkdir",  .method = HTTP_POST, .handler = handle_api_mkdir },
        { .uri = "/api/rm",     .method = HTTP_POST, .handler = handle_api_rm },
        { .uri = "/api/mv",     .method = HTTP_POST, .handler = handle_api_mv },
        { .uri = "/mount",      .method = HTTP_GET,  .handler = handle_mount },
        { .uri = "/dl",         .method = HTTP_GET,  .handler = handle_download },
        { .uri = "/up",         .method = HTTP_POST, .handler = handle_upload },
        { .uri = "/rm",         .method = HTTP_GET,  .handler = handle_legacy_delete },
    };
    for (size_t i = 0; i < sizeof(uris) / sizeof(uris[0]); i++) {
        httpd_register_uri_handler(s_httpd, &uris[i]);
    }
    ESP_LOGI(TAG, "Cyberdeck Web Studio listening on port 80");
    return 0;
}
