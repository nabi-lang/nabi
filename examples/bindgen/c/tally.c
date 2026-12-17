#include "tally.h"

#include <math.h>
#include <stdlib.h>

struct tally {
	double lo, hi, sum, min, max;
	uint64_t below, above, count;
	size_t nbins;
	uint64_t bins[];
};

tally *tally_new(double lo, double hi, unsigned bins)
{
	tally *t;

	if (!(lo < hi) || bins == 0 || bins > TALLY_MAX_BINS)
		return NULL;
	t = calloc(1, sizeof(*t) + bins * sizeof(t->bins[0]));
	if (!t)
		return NULL;
	t->lo = lo;
	t->hi = hi;
	t->nbins = bins;
	return t;
}

void tally_free(tally *t)
{
	free(t);
}

void tally_add(tally *t, double x)
{
	if (t->count == 0 || x < t->min)
		t->min = x;
	if (t->count == 0 || x > t->max)
		t->max = x;
	t->count++;
	t->sum += x;
	if (x < t->lo) {
		t->below++;
	} else if (x >= t->hi) {
		t->above++;
	} else {
		size_t i = (size_t)((x - t->lo) / (t->hi - t->lo) * (double)t->nbins);
		t->bins[i < t->nbins ? i : t->nbins - 1]++;
	}
}

tally_status tally_summarize(const tally *t, tally_summary *out)
{
	if (t->count == 0)
		return TALLY_EMPTY;
	out->count = t->count;
	out->below = t->below;
	out->above = t->above;
	out->mean = t->sum / (double)t->count;
	out->min = t->min;
	out->max = t->max;
	out->sum_rounded = (long)floor(t->sum + 0.5);
	return TALLY_OK;
}

size_t tally_bins(const tally *t)
{
	return t->nbins;
}

uint64_t tally_bin(const tally *t, size_t i)
{
	return i < t->nbins ? t->bins[i] : 0;
}

const char *tally_status_name(tally_status s)
{
	switch (s) {
	case TALLY_OK: return "ok";
	case TALLY_EMPTY: return "empty";
	case TALLY_BAD_RANGE: return "bad range";
	case TALLY_NO_MEMORY: return "no memory";
	}
	return "unknown";
}
