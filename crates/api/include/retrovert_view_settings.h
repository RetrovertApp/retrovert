/* Retrovert View Settings Service C ABI (`retrovert.settings.v1`).
 *
 * Mirrors `retrovert_view_api::settings` (`crates/api/src/settings.rs`).
 * All callbacks must be called serially on the UI thread with `vtable->ctx`.
 * All non-null strings must be valid NUL-terminated UTF-8 for the duration of the call.
 * Booleans are passed as `uint8_t` (0 = false, non-zero = true).
 * Zero-initialize the entire `RvSettingEntry` (e.g. `RvSettingEntry e = {0};`) before
 * assigning active fields so optional pointers and `reserved` are never indeterminate.
 * Non-zero `reserved` bytes are rejected.
 * `register_table` uses first-registration-wins semantics (re-registering an existing
 * `module_id` returns `RV_SETTING_OK` without modifying its schema) and enforces a limit
 * of 1024 entries per registration and 1024 choices per choice row.
 * `get_string` writes raw UTF-8 bytes (not NUL-terminated) into `buf` (up to `buf_len`)
 * and always writes the full byte length into `*out_len` even when truncated or `buf == NULL`.
 * `out_xy` / `value_xy` must address 2 aligned `float`s; `out_xyz` / `value_xyz` must
 * address 3 aligned `float`s. `entries` and choice arrays must be non-null and aligned
 * whenever their count is non-zero.
 *
 * Note: `RvSettingResult` codes are specific to `retrovert.settings.v1` and differ
 * from playback `RVSettingsResult` in `retrovert/settings.h`.
 */

#ifndef RETROVERT_VIEW_SETTINGS_H
#define RETROVERT_VIEW_SETTINGS_H

#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define RV_SETTINGS_SERVICE_NAME "retrovert.settings.v1"

#define RV_VIEW_SETTINGS_COUNT_LIMIT 1024u
#define RV_SETTING_CHOICE_COUNT_LIMIT 1024u

#define RV_SETTING_FLOAT      0x1000u
#define RV_SETTING_INT        0x1001u
#define RV_SETTING_BOOL       0x1002u
#define RV_SETTING_INT_CHOICE 0x1003u
#define RV_SETTING_STR_CHOICE 0x1004u
#define RV_SETTING_STRING     0x1005u
#define RV_SETTING_VEC2       0x1006u
#define RV_SETTING_VEC3       0x1007u

typedef enum RvSettingResult {
    RV_SETTING_OK              = 0,
    RV_SETTING_NOT_FOUND       = 1,
    RV_SETTING_DUPLICATED_ID   = 2,
    RV_SETTING_WRONG_TYPE      = 3,
    RV_SETTING_MODULE_NOT_FOUND = 4,
    RV_SETTING_OUT_OF_RANGE    = 5,
    RV_SETTING_INVALID         = 6,
} RvSettingResult;

typedef struct RvSettingIntChoice {
    const char* name;
    int32_t value;
} RvSettingIntChoice;

typedef struct RvSettingStrChoice {
    const char* name;
    const char* value;
} RvSettingStrChoice;

typedef struct RvSettingEntry {
    const char* id;
    const char* name;
    const char* desc;
    const char* group;
    uint32_t kind;
    uint8_t has_range;
    uint8_t bool_default;
    uint8_t reserved[2];
    int32_t int_default;
    int32_t int_min;
    int32_t int_max;
    float float_default[3];
    float float_min[3];
    float float_max[3];
    const char* str_default;
    const RvSettingIntChoice* int_choices;
    uint64_t int_choices_count;
    const RvSettingStrChoice* str_choices;
    uint64_t str_choices_count;
} RvSettingEntry;

typedef struct RvSettingsVtable {
    void* ctx;
    int32_t (*register_table)(void* ctx, const char* module_id, const char* display_name,
                              const char* category, const RvSettingEntry* entries, uint64_t count);
    int32_t (*get_bool)(void* ctx, const char* module_id, const char* id, uint8_t* out);
    int32_t (*get_int)(void* ctx, const char* module_id, const char* id, int32_t* out);
    int32_t (*get_float)(void* ctx, const char* module_id, const char* id, float* out);
    int32_t (*get_vec2)(void* ctx, const char* module_id, const char* id, float* out_xy);
    int32_t (*get_vec3)(void* ctx, const char* module_id, const char* id, float* out_xyz);
    int32_t (*get_string)(void* ctx, const char* module_id, const char* id, uint8_t* buf,
                          uint64_t buf_len, uint64_t* out_len);
    int32_t (*set_bool)(void* ctx, const char* module_id, const char* id, uint8_t value);
    int32_t (*set_int)(void* ctx, const char* module_id, const char* id, int32_t value);
    int32_t (*set_float)(void* ctx, const char* module_id, const char* id, float value);
    int32_t (*set_vec2)(void* ctx, const char* module_id, const char* id, const float* value_xy);
    int32_t (*set_vec3)(void* ctx, const char* module_id, const char* id, const float* value_xyz);
    int32_t (*set_string)(void* ctx, const char* module_id, const char* id, const char* value);
} RvSettingsVtable;

#if defined(__STDC_VERSION__) && __STDC_VERSION__ >= 201112L && (defined(__LP64__) || defined(_WIN64))
#include <stddef.h>
_Static_assert(sizeof(RvSettingIntChoice) == 16, "RvSettingIntChoice size");
_Static_assert(offsetof(RvSettingIntChoice, value) == 8, "RvSettingIntChoice::value offset");
_Static_assert(sizeof(RvSettingStrChoice) == 16, "RvSettingStrChoice size");
_Static_assert(offsetof(RvSettingStrChoice, value) == 8, "RvSettingStrChoice::value offset");
_Static_assert(sizeof(RvSettingEntry) == 128, "RvSettingEntry size");
_Static_assert(offsetof(RvSettingEntry, int_default) == 40, "RvSettingEntry::int_default offset");
_Static_assert(offsetof(RvSettingEntry, float_default) == 52, "RvSettingEntry::float_default offset");
_Static_assert(offsetof(RvSettingEntry, str_default) == 88, "RvSettingEntry::str_default offset");
_Static_assert(offsetof(RvSettingEntry, int_choices) == 96, "RvSettingEntry::int_choices offset");
_Static_assert(offsetof(RvSettingEntry, str_choices) == 112, "RvSettingEntry::str_choices offset");
_Static_assert(offsetof(RvSettingEntry, str_choices_count) == 120, "RvSettingEntry::str_choices_count offset");
_Static_assert(sizeof(RvSettingsVtable) == 14 * sizeof(void*), "RvSettingsVtable size");
#endif

#ifdef __cplusplus
}
#endif

#endif /* RETROVERT_VIEW_SETTINGS_H */
