#pragma once
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct {
    uint8_t event_type; // 1 = підключено донгл, 2 = відключено, 3 = натиснуто клавішу, 4 = відпущено клавішу
    uint8_t ascii;      // розпізнаний символ ASCII (або 0 для спецклавіш)
    uint8_t keycode;    // сирий HID Usage ID
    uint8_t modifiers;  // бітова маска модифікаторів (Shift/Ctrl/Alt)
} usb_kbd_event_t;

int usb_kbd_init(void);
bool usb_kbd_poll(usb_kbd_event_t *out_event);
int elf_sync_exec_mem(void *addr, size_t size);

typedef struct {
    uint32_t task_num;
    uint32_t stack_free_bytes;
    uint16_t cpu_permille;
    int8_t core_id;
    uint8_t state;
    uint8_t priority;
    char name[20];
} sys_rtos_task_t;

int sys_collect_rtos_stats(
    sys_rtos_task_t *out_tasks,
    int max_tasks,
    uint8_t *out_cpu0_pct,
    uint8_t *out_cpu1_pct
);

#ifdef __cplusplus
}
#endif
