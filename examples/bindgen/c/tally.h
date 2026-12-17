/* tally: a histogram of doubles over a fixed range. */
#ifndef TALLY_H
#define TALLY_H

#include <stddef.h>
#include <stdint.h>

#define TALLY_VERSION 3
#define TALLY_MAX_BINS 64

typedef enum tally_status {
	TALLY_OK = 0,
	TALLY_EMPTY = 1,
	TALLY_BAD_RANGE = 2,
	TALLY_NO_MEMORY = 3,
} tally_status;

/* A path separator, which differs by target. */
#if defined(_WIN32)
#define TALLY_PATH_SEP '\\'
#else
#define TALLY_PATH_SEP '/'
#endif

typedef struct tally_summary {
	uint64_t count;
	uint64_t below; /* samples under lo */
	uint64_t above; /* samples at hi or over */
	double mean;
	double min;
	double max;
	/* long: 64 bits on Linux and macOS, 32 on Windows. */
	long sum_rounded;
} tally_summary;

typedef struct tally tally;

/* NULL on a bad range, zero bins, more than TALLY_MAX_BINS, or no memory. */
tally *tally_new(double lo, double hi, unsigned bins);
void tally_free(tally *t);
void tally_add(tally *t, double x);
tally_status tally_summarize(const tally *t, tally_summary *out);
size_t tally_bins(const tally *t);
uint64_t tally_bin(const tally *t, size_t i);
const char *tally_status_name(tally_status s);

/* Inline: no symbol to link, so bindgen's --c-shim wraps it. */
static inline double tally_spread(const tally_summary *s)
{
	return s->count ? s->max - s->min : 0.0;
}

#endif
