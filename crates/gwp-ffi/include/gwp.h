#pragma once
#include <stdint.h>
#include <stddef.h>

#ifdef __cplusplus
extern "C" {
#endif
typedef struct Gwp Gwp;
typedef struct GwpMount GwpMount;
/* All paths are UTF-8. Keys are raw 32-byte buffers. Secret may be NULL.
 * Error text is thread-local and valid until the next failure on that thread.
 * A handle may be read concurrently. Never close it during a call. */
uint32_t gwp_abi(void);
const char *gwp_error(void);
Gwp *gwp_open(const char *file, const uint8_t public_key[32],const uint8_t *secret);
int32_t gwp_verify(const Gwp *handle);
int64_t gwp_index(const Gwp *handle, uint8_t *out, size_t capacity);
int64_t gwp_block(const Gwp *handle, uint32_t index, uint8_t *out, size_t capacity);
void gwp_close(Gwp *handle);
/* The manifest argument is an authenticated v1 JSON Envelope, not a path.
 * For gwp_index and gwp_block pass NULL,0 to query required size. */
GwpMount *gwp_mount(const char *root,const char *manifest,const char *channel,
    uint64_t minimum_generation,const uint8_t public_key[32],const uint8_t *secret,uint32_t cache_mib);
int64_t gwp_length(const GwpMount *handle,const char *name);
int64_t gwp_read(const GwpMount *handle,const char *name,uint64_t offset,uint8_t *out,size_t len);
void gwp_unmount(GwpMount *handle);
#ifdef __cplusplus
}
#endif