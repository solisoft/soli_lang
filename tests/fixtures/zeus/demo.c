/* A library with the ABI `zeus build --lib` produces, written by hand: these
   tests are about the side that calls, and CI has a C compiler but no Zeus. */
#ifndef ANSWER
#define ANSWER 42
#endif

#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct { union { int64_t i; double f; void *p; } v; int64_t len; } ZSlot;

static const char *error = "";

const char *zeus_error(void) { return error; }
void zeus_free(void *p) { free(p); }
const char *zeus_manifest(void) {
  return "{\"module\":\"demo\",\"abi\":"
#ifdef OTHER_ABI
         "3"
#else
         "2"
#endif
         ",\"functions\":["
         "{\"name\":\"sum\",\"params\":[{\"name\":\"xs\",\"type\":\"Float[]\",\"writes\":false}],\"returns\":\"Float\",\"effects\":[]},"
         "{\"name\":\"scale\",\"params\":[{\"name\":\"xs\",\"type\":\"Int[]\",\"writes\":true},{\"name\":\"by\",\"type\":\"Int\"}],\"returns\":null,\"effects\":[]},"
         "{\"name\":\"shout\",\"params\":[{\"name\":\"text\",\"type\":\"String\"}],\"returns\":\"String\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"spoil\",\"params\":[{\"name\":\"xs\",\"type\":\"Int[]\",\"writes\":true}],\"returns\":null,\"effects\":[]},"
         "{\"name\":\"total\",\"params\":[{\"name\":\"data\",\"type\":\"Byte[]\",\"writes\":false}],\"returns\":\"Int\",\"effects\":[]},"
         "{\"name\":\"negate\",\"params\":[{\"name\":\"flags\",\"type\":\"Bool[]\",\"writes\":true},{\"name\":\"really\",\"type\":\"Bool\"}],\"returns\":\"Bool\",\"effects\":[]},"
         "{\"name\":\"zero\",\"params\":[{\"name\":\"data\",\"type\":\"Byte[]\",\"writes\":true},{\"name\":\"with\",\"type\":\"Byte\"}],\"returns\":\"Byte\",\"effects\":[]},"
         "{\"name\":\"same\",\"params\":[{\"name\":\"a\",\"type\":\"Int[]\",\"writes\":true},{\"name\":\"b\",\"type\":\"Int[]\",\"writes\":false}],\"returns\":\"Int\",\"effects\":[]},"
         "{\"name\":\"answer\",\"params\":[],\"returns\":\"Int\",\"effects\":[]},"
         "{\"name\":\"garbled\",\"params\":[],\"returns\":\"String\",\"effects\":[]},"
         "{\"name\":\"nine\",\"params\":[{\"name\":\"out\",\"type\":\"Float[]\",\"writes\":true},{\"name\":\"n1\",\"type\":\"Int\"},{\"name\":\"n2\",\"type\":\"Int\"},{\"name\":\"n3\",\"type\":\"Int\"},{\"name\":\"n4\",\"type\":\"Int\"},{\"name\":\"n5\",\"type\":\"Int\"},{\"name\":\"n6\",\"type\":\"Int\"},{\"name\":\"n7\",\"type\":\"Int\"},{\"name\":\"n8\",\"type\":\"Int\"}],\"returns\":null,\"effects\":[]},"
         "{\"name\":\"upto\",\"params\":[{\"name\":\"n\",\"type\":\"Int\"}],\"returns\":\"Int[]\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"halves\",\"params\":[{\"name\":\"n\",\"type\":\"Int\"}],\"returns\":\"Float[]\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"eighths\",\"params\":[{\"name\":\"n\",\"type\":\"Int\"}],\"returns\":\"Float32[]\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"odd\",\"params\":[{\"name\":\"n\",\"type\":\"Int\"}],\"returns\":\"Bool[]\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"raw\",\"params\":[{\"name\":\"n\",\"type\":\"Int\"}],\"returns\":\"Byte[]\",\"effects\":[\"allocates\"]},"
         "{\"name\":\"multiply\",\"params\":[{\"name\":\"xs\",\"type\":\"Float32[]\",\"writes\":true},{\"name\":\"by\",\"type\":\"Float32\"}],\"returns\":\"Float32\",\"effects\":[]}"
         "]}";
}

static int32_t text(ZSlot *r, const char *s, int64_t len) {
  char *p = malloc((size_t)len + 1);
  memcpy(p, s, (size_t)len);
  r->v.p = p;
  r->len = len;
  return 0;
}

/* An array for the caller, of items of `size` bytes: null when it is empty. */
static void *array(ZSlot *r, int64_t n, size_t size) {
  r->len = n;
  return r->v.p = n ? malloc((size_t)n * size) : 0;
}

int32_t zeus_call(int32_t index, const ZSlot *a, ZSlot *r) {
  switch (index) {
  case 0: {
    const double *xs = a[0].v.p;
    r->v.f = 0;
    for (int64_t i = 0; i < a[0].len; i++) r->v.f += xs[i];
    return 0;
  }
  case 1: {
    int64_t *xs = a[0].v.p;
    for (int64_t i = 0; i < a[0].len; i++) xs[i] *= a[1].v.i;
    return 0;
  }
  case 2: {
    text(r, a[0].v.p, a[0].len);
    for (char *p = r->v.p, *end = p + r->len; p < end; p++) if (*p >= 'a' && *p <= 'z') *p -= 32;
    return 0;
  }
  case 3:
    ((int64_t *)a[0].v.p)[0] = 666;
    error = "index 9 is out of bounds (length 2) at demo.zs:4:7";
    return 1;
  case 4: {
    const uint8_t *p = a[0].v.p;
    r->v.i = 0;
    for (int64_t i = 0; i < a[0].len; i++) r->v.i += p[i];
    return 0;
  }
  case 5: {
    uint8_t *p = a[0].v.p;
    for (int64_t i = 0; a[1].v.i && i < a[0].len; i++) p[i] = !p[i];
    r->v.i = a[1].v.i;
    return 0;
  }
  case 6:
    memset(a[0].v.p, (int)a[1].v.i, (size_t)a[0].len);
    r->v.i = a[1].v.i;
    return 0;
  case 7:
    ((int64_t *)a[0].v.p)[0] = 41;
    r->v.i = ((const int64_t *)a[1].v.p)[0];
    return 0;
  case 8:
    r->v.i = ANSWER;
    return 0;
  case 9:
    return text(r, "\xff\xfe", 2);
  case 10:
    for (int64_t i = 0; i < 8; i++) ((double *)a[0].v.p)[i] = a[i + 1].v.i + 0.5;
    return 0;
  case 11: {
    int64_t *xs = array(r, a[0].v.i, sizeof *xs);
    for (int64_t i = 0; i < r->len; i++) xs[i] = i;
    return 0;
  }
  case 12: {
    double *xs = array(r, a[0].v.i, sizeof *xs);
    for (int64_t i = 0; i < r->len; i++) xs[i] = (double)i / 2;
    return 0;
  }
  case 13: {
    float *xs = array(r, a[0].v.i, sizeof *xs);
    for (int64_t i = 0; i < r->len; i++) xs[i] = (float)i / 8;
    return 0;
  }
  case 14: {
    uint8_t *xs = array(r, a[0].v.i, 1);
    for (int64_t i = 0; i < r->len; i++) xs[i] = i % 2;
    return 0;
  }
  case 15: {
    uint8_t *xs = array(r, a[0].v.i, 1);
    for (int64_t i = 0; i < r->len; i++) xs[i] = (uint8_t)(250 + i);
    return 0;
  }
  case 16: {
    float *xs = a[0].v.p, by = (float)a[1].v.f;
    for (int64_t i = 0; i < a[0].len; i++) xs[i] *= by;
    r->v.f = by;
    return 0;
  }
  }
  return 1;
}
