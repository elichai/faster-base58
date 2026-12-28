// Test-only C driver. Only the payload is secret. Count, address and
// backend are public. The Rust consumer discards even the validity flag.
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <valgrind/memcheck.h>

extern void encode32(const uint8_t *, size_t);
extern void encode64(const uint8_t *, size_t);
extern void decode32(const uint8_t *, size_t);
extern void decode64(const uint8_t *, size_t);
extern void padded(const uint8_t *, size_t);

int main(void) {
    if (!RUNNING_ON_VALGRIND) {
        fputs("Run under Valgrind Memcheck\n", stderr);
        return 2;
    }
    uint8_t x[88];
    for (unsigned i = 0; i < 256; ++i) {
        memset(x, i, sizeof x);
        VALGRIND_MAKE_MEM_UNDEFINED(x, sizeof x);
        encode32(x, 1);
        encode64(x, 1);
        decode32(x, 1);
        decode64(x, 1);
        padded(x, 1);
        VALGRIND_MAKE_MEM_DEFINED(x, sizeof x);
    }
    for (size_t i = 0; i < sizeof x; ++i) {
        memset(x, '2', sizeof x);
        x[i] = '0';
        VALGRIND_MAKE_MEM_UNDEFINED(x, sizeof x);
        decode32(x, 1);
        decode64(x, 1);
        VALGRIND_MAKE_MEM_DEFINED(x, sizeof x);
    }
    return 0;
}
