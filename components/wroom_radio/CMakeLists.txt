idf_component_register(
    SRCS "wroom_radio.c" "sdcard_web.c" "audio_player.c" "bt_audio.c"
    INCLUDE_DIRS "."
    REQUIRES nvs_flash esp_event esp_netif esp_wifi driver fatfs sdmmc esp_http_server vfs bt
    WHOLE_ARCHIVE
)
