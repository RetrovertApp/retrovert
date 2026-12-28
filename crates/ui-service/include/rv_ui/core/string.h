#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

#ifdef __cplusplus
extern "C" {
#endif

// Explicit packed layout matching Rust `retrovert_ui_service::sys::RawStr`
// (bits 0..62 = byte length, bit 62 = is_static, bit 63 = is_ascii).
#define RV_STRING_LEN_MASK ((UINT64_C(1) << 62) - UINT64_C(1))
#define RV_STRING_STATIC_BIT (UINT64_C(1) << 62)
#define RV_STRING_ASCII_BIT (UINT64_C(1) << 63)

typedef struct RvString {
    const char* data;
    uint64_t packed;
} RvString;

#ifdef __cplusplus
#define RV_UI_STATIC_ASSERT static_assert
#else
#define RV_UI_STATIC_ASSERT _Static_assert
#endif

RV_UI_STATIC_ASSERT(sizeof(void*) == 8, "Retrovert UI service ABI requires 64-bit pointers");
RV_UI_STATIC_ASSERT(
    sizeof(RvString) == 16 && offsetof(RvString, data) == 0 && offsetof(RvString, packed) == 8,
    "RvString ABI layout");

#undef RV_UI_STATIC_ASSERT

static inline uint64_t rv_string_len(RvString str) {
    return str.packed & RV_STRING_LEN_MASK;
}

static inline RvString rv_string_empty(void) {
    RvString result = {NULL, 0};
    return result;
}

static inline RvString rv_string_from_cstr_len(const char* cstr, uint64_t len) {
    RvString result = {cstr, len & RV_STRING_LEN_MASK};
    return result;
}

static inline RvString rv_string_from_cstr(const char* cstr) {
    return cstr ? rv_string_from_cstr_len(cstr, (uint64_t)strlen(cstr)) : rv_string_empty();
}

// Conservative UTF-8-safe literal constructor (`is_ascii = 0`).
// ASCII-only literal constructor (`is_ascii = 1`); caller guarantees all bytes are < 0x80.
#ifdef __cplusplus
#define RV_S(str)                                                                              \
    (RvString{                                                                                 \
        ("" str ""),                                                                           \
        (((uint64_t)(sizeof(str) - 1)) & RV_STRING_LEN_MASK) | RV_STRING_STATIC_BIT,           \
    })

#define RV_S_ASCII(str)                                                                        \
    (RvString{                                                                                 \
        ("" str ""),                                                                           \
        (((uint64_t)(sizeof(str) - 1)) & RV_STRING_LEN_MASK) | RV_STRING_STATIC_BIT            \
            | RV_STRING_ASCII_BIT,                                                             \
    })
#else
#define RV_S(str)                                                                              \
    ((RvString){                                                                               \
        .data = ("" str ""),                                                                   \
        .packed = (((uint64_t)(sizeof(str) - 1)) & RV_STRING_LEN_MASK) | RV_STRING_STATIC_BIT, \
    })

#define RV_S_ASCII(str)                                                                        \
    ((RvString){                                                                               \
        .data = ("" str ""),                                                                   \
        .packed = (((uint64_t)(sizeof(str) - 1)) & RV_STRING_LEN_MASK) | RV_STRING_STATIC_BIT  \
                  | RV_STRING_ASCII_BIT,                                                       \
    })
#endif

#ifdef __cplusplus
}
#endif
