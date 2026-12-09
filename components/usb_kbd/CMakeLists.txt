idf_component_register(
    SRCS "usb_kbd.c"
    INCLUDE_DIRS "."
    REQUIRES usb freertos log esp_mm esp_timer heap
    WHOLE_ARCHIVE
)
