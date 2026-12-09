#include "usb_kbd.h"
#include "esp_cache.h"
#include "esp_timer.h"
#include "esp_heap_caps.h"
#include <string.h>
#include "freertos/FreeRTOS.h"
#include "freertos/task.h"
#include "freertos/queue.h"
#include "esp_log.h"
#include "usb/usb_host.h"

static const char *TAG = "USB_KBD";
#define MAX_HID_EPS 4

typedef struct {
    usb_host_client_handle_t client_hdl;
    usb_device_handle_t dev_hdl;
    volatile uint8_t pending_addr;
    volatile bool dev_gone;
    uint8_t claimed_ifc[MAX_HID_EPS];
    uint8_t claimed_cnt;
    usb_transfer_t *xfers[MAX_HID_EPS];
    uint8_t xfer_cnt;
    uint8_t prev_keys[6];
    uint8_t prev_mods;
    bool caps_lock;
    bool fn_held;
    bool fn_used;
    uint8_t fn_consumed_mods;
    uint8_t mapped_kc[256];
    uint8_t mapped_ascii[256];
} kbd_state_t;

static kbd_state_t s_kbd;
static QueueHandle_t s_queue;

static uint8_t hid_keycode_to_ascii(uint8_t kc, uint8_t mods, bool caps) {
    bool shift = (mods & 0x22) != 0; // Left або Right Shift
    bool upper = shift ^ caps;

    if (kc >= 0x04 && kc <= 0x1D) {
        return (uint8_t)((upper ? 'A' : 'a') + (kc - 0x04));
    }
    if (kc >= 0x1E && kc <= 0x26) {
        static const char shifted_nums[] = "!@#$%^&*(";
        return shift ? (uint8_t)shifted_nums[kc - 0x1E] : (uint8_t)('1' + (kc - 0x1E));
    }
    switch (kc) {
        case 0x27: return shift ? ')' : '0';
        case 0x28: return '\n'; // Enter
        case 0x29: return 0x1B; // Esc
        case 0x2A: return 0x08; // Backspace
        case 0x2B:
        case 0x39: return '\t'; // Tab (та короткий тап по Caps Lock)
        case 0x2C: return ' ';  // Space
        case 0x2D: return shift ? '_' : '-';
        case 0x2E: return shift ? '+' : '=';
        case 0x2F: return shift ? '{' : '[';
        case 0x30: return shift ? '}' : ']';
        case 0x31: return shift ? '|' : '\\';
        case 0x33: return shift ? ':' : ';';
        case 0x34: return shift ? '"' : '\'';
        case 0x35: return shift ? '~' : '`';
        case 0x36: return shift ? '<' : ',';
        case 0x37: return shift ? '>' : '.';
        case 0x38: return shift ? '?' : '/';
        default:   return 0;
    }
}

static bool fn_translate_mod_bit(uint8_t bit, uint8_t *out_kc, uint8_t *out_ascii) {
    switch (bit) {
        case 0: // Left Ctrl  -> '|'
        case 4: // Right Ctrl -> '|'
            *out_kc = 0x31;
            *out_ascii = '|';
            return true;
        case 1: // Left Shift  -> '\'
        case 5: // Right Shift -> '\'
            *out_kc = 0x31;
            *out_ascii = '\\';
            return true;
        case 2: // Left Alt -> '{'
            *out_kc = 0x2F;
            *out_ascii = '{';
            return true;
        case 6: // Right Alt (AltGr) -> '}'
            *out_kc = 0x30;
            *out_ascii = '}';
            return true;
        default:
            return false;
    }
}

static void fn_translate_key(uint8_t kc, uint8_t mods, bool caps, uint8_t *out_kc, uint8_t *out_ascii) {
    bool shift = (mods & 0x22) != 0;
    switch (kc) {
        // Row 1: Esc->~, Q->`, W..P->1..9, Del->0
        case 0x29: *out_kc = 0x35; *out_ascii = '~';  return;
        case 0x14: *out_kc = 0x35; *out_ascii = shift ? '~' : '`'; return;
        case 0x1A: *out_kc = 0x1E; *out_ascii = '1';  return;
        case 0x08: *out_kc = 0x1F; *out_ascii = '2';  return;
        case 0x15: *out_kc = 0x20; *out_ascii = '3';  return;
        case 0x17: *out_kc = 0x21; *out_ascii = '4';  return;
        case 0x1C: *out_kc = 0x22; *out_ascii = '5';  return;
        case 0x18: *out_kc = 0x23; *out_ascii = '6';  return;
        case 0x0C: *out_kc = 0x24; *out_ascii = '7';  return;
        case 0x12: *out_kc = 0x25; *out_ascii = '8';  return;
        case 0x13: *out_kc = 0x26; *out_ascii = '9';  return;
        case 0x4C: *out_kc = 0x27; *out_ascii = '0';  return;

        // Row 2: A..L -> !..(, Backspace -> )
        case 0x04: *out_kc = 0x1E; *out_ascii = '!';  return;
        case 0x16: *out_kc = 0x1F; *out_ascii = '@';  return;
        case 0x07: *out_kc = 0x20; *out_ascii = '#';  return;
        case 0x09: *out_kc = 0x21; *out_ascii = '$';  return;
        case 0x0A: *out_kc = 0x22; *out_ascii = '%';  return;
        case 0x0B: *out_kc = 0x23; *out_ascii = '^';  return;
        case 0x0D: *out_kc = 0x24; *out_ascii = '&';  return;
        case 0x0E: *out_kc = 0x25; *out_ascii = '*';  return;
        case 0x0F: *out_kc = 0x26; *out_ascii = '(';  return;
        case 0x2A: *out_kc = 0x27; *out_ascii = ')';  return;

        // Row 3: Z..M -> < > ' " ; : ,   ?/ -> .   Up -> PgUp
        case 0x1D: *out_kc = 0x36; *out_ascii = '<';  return;
        case 0x1B: *out_kc = 0x37; *out_ascii = '>';  return;
        case 0x06: *out_kc = 0x34; *out_ascii = '\''; return;
        case 0x19: *out_kc = 0x34; *out_ascii = '"';  return;
        case 0x05: *out_kc = 0x33; *out_ascii = ';';  return;
        case 0x11: *out_kc = 0x33; *out_ascii = ':';  return;
        case 0x10: *out_kc = 0x36; *out_ascii = ',';  return;
        case 0x38: *out_kc = 0x37; *out_ascii = '.';  return;
        case 0x52: *out_kc = 0x4B; *out_ascii = 0;    return;

        // Row 4: -_ -> [, =+ -> ], Left -> Home, Down -> PgDn, Right -> End
        case 0x2D: *out_kc = 0x2F; *out_ascii = '[';  return;
        case 0x2E: *out_kc = 0x30; *out_ascii = ']';  return;
        case 0x50: *out_kc = 0x4A; *out_ascii = 0;    return;
        case 0x51: *out_kc = 0x4E; *out_ascii = 0;    return;
        case 0x4F: *out_kc = 0x4D; *out_ascii = 0;    return;

        default:
            *out_kc = kc;
            *out_ascii = hid_keycode_to_ascii(kc, mods, caps);
            return;
    }
}

static bool key_in_array(uint8_t kc, const uint8_t *arr, size_t len) {
    for (size_t i = 0; i < len; i++) {
        if (arr[i] == kc) return true;
    }
    return false;
}

static void process_kbd_report(const uint8_t *data, int len, uintptr_t proto) {
    const uint8_t *keys = NULL;
    uint8_t mods = 0;

    // Стандартний 8-байтний Boot Keyboard репорт або 9-байтний з Report ID = 1
    if (len >= 8 && (proto == 1 || data[1] == 0x00)) {
        mods = data[0];
        keys = &data[2];
    } else if (len >= 9 && data[0] == 0x01 && data[2] == 0x00) {
        mods = data[1];
        keys = &data[3];
    } else {
        ESP_LOGI(TAG, "HID raw (%d B, proto=%u): %02X %02X %02X %02X",
                 len, (unsigned)proto,
                 len > 0 ? data[0] : 0, len > 1 ? data[1] : 0,
                 len > 2 ? data[2] : 0, len > 3 ? data[3] : 0);
        return;
    }

    // 1. Caps Lock (0x39) як Hold-Fn модифікатор (короткий тап без інших клавіш = Tab)
    bool caps_now = key_in_array(0x39, keys, 6);
    bool caps_prev = key_in_array(0x39, s_kbd.prev_keys, 6);
    if (caps_now && !caps_prev) {
        s_kbd.fn_held = true;
        s_kbd.fn_used = false;
    }

    // 2. Обробка відпускання модифікаторів (включно з тими, що були натиснуті як Fn-символи | \ { })
    uint8_t changed_mods = mods ^ s_kbd.prev_mods;
    if (changed_mods != 0) {
        for (uint8_t bit = 0; bit < 8; bit++) {
            uint8_t mask = (uint8_t)(1u << bit);
            if ((changed_mods & mask) && !(mods & mask)) {
                if (s_kbd.fn_consumed_mods & mask) {
                    s_kbd.fn_consumed_mods &= (uint8_t)(~mask);
                    uint8_t mkc = 0, masc = 0;
                    if (fn_translate_mod_bit(bit, &mkc, &masc)) {
                        usb_kbd_event_t revt = {
                            .event_type = 4,
                            .ascii = masc,
                            .keycode = mkc,
                            .modifiers = (uint8_t)(mods & (uint8_t)(~s_kbd.fn_consumed_mods)),
                        };
                        xQueueSend(s_queue, &revt, 0);
                    }
                } else {
                    usb_kbd_event_t mevt = {
                        .event_type = 4,
                        .ascii = 0,
                        .keycode = (uint8_t)(0xE0 + bit),
                        .modifiers = (uint8_t)(mods & (uint8_t)(~s_kbd.fn_consumed_mods)),
                    };
                    xQueueSend(s_queue, &mevt, 0);
                }
            }
        }
    }

    uint8_t eff_mods = (uint8_t)(mods & (uint8_t)(~s_kbd.fn_consumed_mods));

    // 3. Відпускання звичайних клавіш (крім Caps 0x39)
    for (int i = 0; i < 6; i++) {
        uint8_t pkc = s_kbd.prev_keys[i];
        if (pkc >= 0x04 && pkc != 0x39 && !key_in_array(pkc, keys, 6)) {
            uint8_t emit_kc = s_kbd.mapped_kc[pkc] ? s_kbd.mapped_kc[pkc] : pkc;
            uint8_t emit_asc = s_kbd.mapped_kc[pkc]
                ? s_kbd.mapped_ascii[pkc]
                : hid_keycode_to_ascii(pkc, eff_mods, s_kbd.caps_lock);
            s_kbd.mapped_kc[pkc] = 0;
            s_kbd.mapped_ascii[pkc] = 0;
            usb_kbd_event_t evt = {
                .event_type = 4,
                .ascii = emit_asc,
                .keycode = emit_kc,
                .modifiers = eff_mods,
            };
            xQueueSend(s_queue, &evt, 0);
        }
    }

    // 4. Натискання нових модифікаторів (якщо Caps затиснутий -> | \ { }, інакше звичайні модифікатори)
    if (changed_mods != 0) {
        for (uint8_t bit = 0; bit < 8; bit++) {
            uint8_t mask = (uint8_t)(1u << bit);
            if ((changed_mods & mask) && (mods & mask)) {
                uint8_t mkc = 0, masc = 0;
                if (s_kbd.fn_held && fn_translate_mod_bit(bit, &mkc, &masc)) {
                    s_kbd.fn_used = true;
                    s_kbd.fn_consumed_mods |= mask;
                    eff_mods = (uint8_t)(mods & (uint8_t)(~s_kbd.fn_consumed_mods));
                    usb_kbd_event_t pevt = {
                        .event_type = 3,
                        .ascii = masc,
                        .keycode = mkc,
                        .modifiers = eff_mods,
                    };
                    xQueueSend(s_queue, &pevt, 0);
                } else {
                    eff_mods = (uint8_t)(mods & (uint8_t)(~s_kbd.fn_consumed_mods));
                    usb_kbd_event_t mevt = {
                        .event_type = 3,
                        .ascii = 0,
                        .keycode = (uint8_t)(0xE0 + bit),
                        .modifiers = eff_mods,
                    };
                    xQueueSend(s_queue, &mevt, 0);
                }
            }
        }
        s_kbd.prev_mods = mods;
    }

    // 5. Натискання звичайних клавіш (крім Caps 0x39)
    for (int i = 0; i < 6; i++) {
        uint8_t kc = keys[i];
        if (kc >= 0x04 && kc != 0x39 && !key_in_array(kc, s_kbd.prev_keys, 6)) {
            uint8_t emit_kc = kc;
            uint8_t emit_asc = 0;
            if (s_kbd.fn_held) {
                s_kbd.fn_used = true;
                fn_translate_key(kc, eff_mods, s_kbd.caps_lock, &emit_kc, &emit_asc);
            } else {
                emit_asc = hid_keycode_to_ascii(kc, eff_mods, s_kbd.caps_lock);
            }
            s_kbd.mapped_kc[kc] = emit_kc;
            s_kbd.mapped_ascii[kc] = emit_asc;
            usb_kbd_event_t evt = {
                .event_type = 3,
                .ascii = emit_asc,
                .keycode = emit_kc,
                .modifiers = eff_mods,
            };
            xQueueSend(s_queue, &evt, 0);
        }
    }

    // 6. Відпускання Caps (0x39): якщо жодна інша клавіша не натискалась -> короткий Tab
    if (!caps_now && caps_prev) {
        bool emit_tab = !s_kbd.fn_used;
        s_kbd.fn_held = false;
        s_kbd.fn_used = false;
        if (emit_tab) {
            usb_kbd_event_t down_evt = {
                .event_type = 3,
                .ascii = '\t',
                .keycode = 0x2B,
                .modifiers = eff_mods,
            };
            usb_kbd_event_t up_evt = {
                .event_type = 4,
                .ascii = '\t',
                .keycode = 0x2B,
                .modifiers = eff_mods,
            };
            xQueueSend(s_queue, &down_evt, 0);
            xQueueSend(s_queue, &up_evt, 0);
        }
    }

    memcpy(s_kbd.prev_keys, keys, 6);
}

static void hid_transfer_cb(usb_transfer_t *transfer) {
    if (transfer->status == USB_TRANSFER_STATUS_COMPLETED && transfer->actual_num_bytes > 0) {
        process_kbd_report(
            transfer->data_buffer,
            transfer->actual_num_bytes,
            (uintptr_t)transfer->context
        );
    }
    if (s_kbd.dev_hdl != NULL &&
        transfer->status != USB_TRANSFER_STATUS_NO_DEVICE &&
        transfer->status != USB_TRANSFER_STATUS_CANCELED) {
        usb_host_transfer_submit(transfer);
    }
}

static void open_and_claim_hid(uint8_t addr) {
    if (usb_host_device_open(s_kbd.client_hdl, addr, &s_kbd.dev_hdl) != ESP_OK) {
        ESP_LOGE(TAG, "Не вдалося відкрити USB пристрій addr=%u", addr);
        return;
    }

    const usb_config_desc_t *cfg = NULL;
    if (usb_host_get_active_config_descriptor(s_kbd.dev_hdl, &cfg) != ESP_OK || !cfg) {
        usb_host_device_close(s_kbd.client_hdl, s_kbd.dev_hdl);
        s_kbd.dev_hdl = NULL;
        return;
    }

    const uint8_t *p = (const uint8_t *)cfg;
    int offset = 0;
    bool cur_valid_hid = false;
    uint8_t cur_ifc = 0, cur_alt = 0, cur_proto = 0;

    while (offset + 2 <= cfg->wTotalLength) {
        uint8_t bLength = p[offset];
        uint8_t bType = p[offset + 1];
        if (bLength == 0) break;

        if (bType == 0x04 && offset + sizeof(usb_intf_desc_t) <= cfg->wTotalLength) {
            const usb_intf_desc_t *intf = (const usb_intf_desc_t *)(p + offset);
            cur_ifc = intf->bInterfaceNumber;
            cur_alt = intf->bAlternateSetting;
            cur_proto = intf->bInterfaceProtocol;
            // Беремо HID інтерфейси, пропускаючи чисту мишу Air Mouse (proto == 2)
            cur_valid_hid = (intf->bInterfaceClass == 0x03 && cur_alt == 0 && cur_proto != 2);
            ESP_LOGI(TAG, "Знайдено інтерфейс #%u: class=0x%02X proto=%u",
                     cur_ifc, intf->bInterfaceClass, cur_proto);
        } else if (bType == 0x05 && cur_valid_hid &&
                   s_kbd.xfer_cnt < MAX_HID_EPS &&
                   offset + sizeof(usb_ep_desc_t) <= cfg->wTotalLength) {
            const usb_ep_desc_t *ep = (const usb_ep_desc_t *)(p + offset);
            bool is_in = (ep->bEndpointAddress & 0x80) != 0;
            bool is_intr = (ep->bmAttributes & 0x03) == 0x03;

            if (is_in && is_intr) {
                if (usb_host_interface_claim(s_kbd.client_hdl, s_kbd.dev_hdl, cur_ifc, cur_alt) == ESP_OK) {
                    s_kbd.claimed_ifc[s_kbd.claimed_cnt++] = cur_ifc;
                    size_t mps = ep->wMaxPacketSize & 0x7FF;
                    if (mps == 0) mps = 8;

                    usb_transfer_t *xfer = NULL;
                    if (usb_host_transfer_alloc(mps, 0, &xfer) == ESP_OK) {
                        xfer->device_handle = s_kbd.dev_hdl;
                        xfer->bEndpointAddress = ep->bEndpointAddress;
                        xfer->callback = hid_transfer_cb;
                        xfer->context = (void *)(uintptr_t)cur_proto;
                        xfer->num_bytes = mps;
                        s_kbd.xfers[s_kbd.xfer_cnt++] = xfer;
                        usb_host_transfer_submit(xfer);
                        ESP_LOGI(TAG, "Підписано на HID EP 0x%02X (mps=%u)", ep->bEndpointAddress, (unsigned)mps);
                    }
                    cur_valid_hid = false; // По одному IN EP на інтерфейс
                }
            }
        }
        offset += bLength;
    }

    if (s_kbd.xfer_cnt > 0) {
        usb_kbd_event_t evt = { .event_type = 1 };
        xQueueSend(s_queue, &evt, 0);
    }
}

static void cleanup_device(void) {
    usb_device_handle_t hdl = s_kbd.dev_hdl;
    s_kbd.dev_hdl = NULL;
    if (hdl) {
        for (uint8_t i = 0; i < s_kbd.claimed_cnt; i++) {
            usb_host_interface_release(s_kbd.client_hdl, hdl, s_kbd.claimed_ifc[i]);
        }
        vTaskDelay(pdMS_TO_TICKS(20));
        for (uint8_t i = 0; i < s_kbd.xfer_cnt; i++) {
            usb_host_transfer_free(s_kbd.xfers[i]);
            s_kbd.xfers[i] = NULL;
        }
        usb_host_device_close(s_kbd.client_hdl, hdl);
    }
    s_kbd.claimed_cnt = 0;
    s_kbd.xfer_cnt = 0;
    s_kbd.prev_mods = 0;
    s_kbd.fn_held = false;
    s_kbd.fn_used = false;
    s_kbd.fn_consumed_mods = 0;
    memset(s_kbd.prev_keys, 0, sizeof(s_kbd.prev_keys));
    memset(s_kbd.mapped_kc, 0, sizeof(s_kbd.mapped_kc));
    memset(s_kbd.mapped_ascii, 0, sizeof(s_kbd.mapped_ascii));

    usb_kbd_event_t evt = { .event_type = 2 };
    xQueueSend(s_queue, &evt, 0);
}

static void client_event_cb(const usb_host_client_event_msg_t *event_msg, void *arg) {
    (void)arg;
    if (event_msg->event == USB_HOST_CLIENT_EVENT_NEW_DEV) {
        s_kbd.pending_addr = event_msg->new_dev.address;
    } else if (event_msg->event == USB_HOST_CLIENT_EVENT_DEV_GONE) {
        s_kbd.dev_gone = true;
    }
}

static void usb_lib_task(void *arg) {
    (void)arg;
    while (1) {
        uint32_t flags = 0;
        usb_host_lib_handle_events(portMAX_DELAY, &flags);
    }
}

static void usb_client_task(void *arg) {
    (void)arg;
    const usb_host_client_config_t client_cfg = {
        .is_synchronous = false,
        .max_num_event_msg = 5,
        .async = {
            .client_event_callback = client_event_cb,
            .callback_arg = NULL,
        },
    };
    ESP_ERROR_CHECK(usb_host_client_register(&client_cfg, &s_kbd.client_hdl));

    while (1) {
        usb_host_client_handle_events(s_kbd.client_hdl, pdMS_TO_TICKS(50));
        if (s_kbd.pending_addr != 0) {
            uint8_t addr = s_kbd.pending_addr;
            s_kbd.pending_addr = 0;
            open_and_claim_hid(addr);
        }
        if (s_kbd.dev_gone) {
            s_kbd.dev_gone = false;
            cleanup_device();
        }
    }
}

int usb_kbd_init(void) {
    s_queue = xQueueCreate(32, sizeof(usb_kbd_event_t));
    if (!s_queue) return -1;

    const usb_host_config_t host_cfg = {
        .skip_phy_setup = false,
        .intr_flags = ESP_INTR_FLAG_LEVEL1,
    };
    esp_err_t err = usb_host_install(&host_cfg);
    if (err != ESP_OK) return (int)err;

    xTaskCreate(usb_lib_task, "usb_lib", 4096, NULL, 5, NULL);
    xTaskCreate(usb_client_task, "usb_hid", 4096, NULL, 5, NULL);
    ESP_LOGI(TAG, "USB Host запущено (очікування донгла HTX-697D)...");
    return 0;
}

bool usb_kbd_poll(usb_kbd_event_t *out_event) {
    if (!s_queue || !out_event) return false;
    return xQueueReceive(s_queue, out_event, 0) == pdTRUE;
}


int elf_sync_exec_mem(void *addr, size_t size) {
    if (!addr || size == 0) {
        return -1;
    }
    esp_err_t err = esp_cache_msync(
        addr,
        size,
        ESP_CACHE_MSYNC_FLAG_DIR_C2M | ESP_CACHE_MSYNC_FLAG_TYPE_DATA | ESP_CACHE_MSYNC_FLAG_UNALIGNED
    );
    (void)esp_cache_msync(
        addr,
        size,
        ESP_CACHE_MSYNC_FLAG_DIR_M2C | ESP_CACHE_MSYNC_FLAG_TYPE_INST | ESP_CACHE_MSYNC_FLAG_UNALIGNED
    );
    __asm__ volatile("fence rw, rw\n\tfence.i" ::: "memory");
    return (int)err;
}

#define MAX_TRACKED_RTOS_TASKS 48

typedef struct {
    uint32_t task_num;
    uint64_t runtime;
    uint16_t last_permille;
} rtos_hist_entry_t;

static rtos_hist_entry_t s_rtos_hist[MAX_TRACKED_RTOS_TASKS];
static int s_rtos_hist_cnt = 0;
static int64_t s_prev_stats_us = 0;
static uint8_t s_last_cpu0_pct = 0;
static uint8_t s_last_cpu1_pct = 0;

int sys_collect_rtos_stats(
    sys_rtos_task_t *out_tasks,
    int max_tasks,
    uint8_t *out_cpu0_pct,
    uint8_t *out_cpu1_pct
) {
#if defined(CONFIG_FREERTOS_USE_TRACE_FACILITY)
    UBaseType_t est = uxTaskGetNumberOfTasks() + 4;
    if (est > 64) est = 64;
    TaskStatus_t *arr = (TaskStatus_t *)heap_caps_malloc(
        est * sizeof(TaskStatus_t),
        MALLOC_CAP_SPIRAM | MALLOC_CAP_8BIT
    );
    if (!arr) {
        arr = (TaskStatus_t *)malloc(est * sizeof(TaskStatus_t));
    }
    if (!arr) {
        if (out_cpu0_pct) *out_cpu0_pct = s_last_cpu0_pct;
        if (out_cpu1_pct) *out_cpu1_pct = s_last_cpu1_pct;
        return 0;
    }

    configRUN_TIME_COUNTER_TYPE dummy_total = 0;
    UBaseType_t count = uxTaskGetSystemState(arr, est, &dummy_total);
    int64_t now_us = esp_timer_get_time();
    int64_t wall_dt = (s_prev_stats_us > 0) ? (now_us - s_prev_stats_us) : now_us;
    bool advance_window = (s_prev_stats_us == 0) || (wall_dt >= 120000);
    if (wall_dt <= 0) wall_dt = 1;

    uint64_t idle0_dt = 0, idle1_dt = 0;
    bool got_idle0 = false, got_idle1 = false;

    rtos_hist_entry_t next_hist[MAX_TRACKED_RTOS_TASKS];
    int next_hist_cnt = 0;
    int written = 0;

    for (UBaseType_t i = 0; i < count; i++) {
        uint32_t tnum = (uint32_t)arr[i].xTaskNumber;
        BaseType_t cid = xTaskGetCoreID(arr[i].xHandle);
        int8_t core = (cid == 0 || cid == 1) ? (int8_t)cid : -1;

        uint64_t cur_rt = 0;
#if defined(CONFIG_FREERTOS_GENERATE_RUN_TIME_STATS)
        cur_rt = (uint64_t)arr[i].ulRunTimeCounter;
#endif
        uint64_t prev_rt = 0;
        uint16_t cached_pm = 0;
        for (int h = 0; h < s_rtos_hist_cnt; h++) {
            if (s_rtos_hist[h].task_num == tnum) {
                prev_rt = s_rtos_hist[h].runtime;
                cached_pm = s_rtos_hist[h].last_permille;
                break;
            }
        }

        uint16_t pm = cached_pm;
        if (advance_window) {
            uint64_t dt = (cur_rt >= prev_rt) ? (cur_rt - prev_rt) : cur_rt;
            uint64_t raw_pm = (dt * 1000ULL) / (uint64_t)wall_dt;
            if (raw_pm > 1000ULL) raw_pm = 1000ULL;
            pm = (uint16_t)raw_pm;

            const char *nm = arr[i].pcTaskName ? arr[i].pcTaskName : "";
            if (strncmp(nm, "IDLE0", 5) == 0 || (strcmp(nm, "IDLE") == 0 && core == 0)) {
                idle0_dt = dt;
                got_idle0 = true;
            } else if (strncmp(nm, "IDLE1", 5) == 0 || (strcmp(nm, "IDLE") == 0 && core == 1)) {
                idle1_dt = dt;
                got_idle1 = true;
            }
        }

        if (next_hist_cnt < MAX_TRACKED_RTOS_TASKS) {
            next_hist[next_hist_cnt].task_num = tnum;
            next_hist[next_hist_cnt].runtime = cur_rt;
            next_hist[next_hist_cnt].last_permille = pm;
            next_hist_cnt++;
        }

        if (out_tasks && written < max_tasks) {
            sys_rtos_task_t *dst = &out_tasks[written++];
            dst->task_num = tnum;
            dst->stack_free_bytes = (uint32_t)arr[i].usStackHighWaterMark * (uint32_t)sizeof(StackType_t);
            dst->cpu_permille = pm;
            dst->core_id = core;
            dst->state = (uint8_t)arr[i].eCurrentState;
            dst->priority = (uint8_t)arr[i].uxCurrentPriority;
            memset(dst->name, 0, sizeof(dst->name));
            if (arr[i].pcTaskName) {
                strncpy(dst->name, arr[i].pcTaskName, sizeof(dst->name) - 1);
            }
        }
    }

    if (advance_window) {
        if (got_idle0) {
            uint64_t idle_pct = (idle0_dt * 100ULL) / (uint64_t)wall_dt;
            if (idle_pct > 100ULL) idle_pct = 100ULL;
            s_last_cpu0_pct = (uint8_t)(100ULL - idle_pct);
        }
        if (got_idle1) {
            uint64_t idle_pct = (idle1_dt * 100ULL) / (uint64_t)wall_dt;
            if (idle_pct > 100ULL) idle_pct = 100ULL;
            s_last_cpu1_pct = (uint8_t)(100ULL - idle_pct);
        }
        memcpy(s_rtos_hist, next_hist, (size_t)next_hist_cnt * sizeof(rtos_hist_entry_t));
        s_rtos_hist_cnt = next_hist_cnt;
        s_prev_stats_us = now_us;
    }

    free(arr);
    if (out_cpu0_pct) *out_cpu0_pct = s_last_cpu0_pct;
    if (out_cpu1_pct) *out_cpu1_pct = s_last_cpu1_pct;
    return written;
#else
    (void)out_tasks;
    (void)max_tasks;
    if (out_cpu0_pct) *out_cpu0_pct = 0;
    if (out_cpu1_pct) *out_cpu1_pct = 0;
    return 0;
#endif
}
