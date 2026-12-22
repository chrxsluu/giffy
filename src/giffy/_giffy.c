#define PY_SSIZE_T_CLEAN
#include <Python.h>
#include <float.h>
#include <math.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define MAX_SIDE 65535  /* GIF stores sizes as 16-bit */
#define LUT_SIZE (64 * 64 * 64)
#define KMEANS_ITERS 1
#define SAMPLE_PIXELS (1 << 20)

typedef struct { int n; int32_t r[256], g[256], b[256]; float fr[256], fg[256], fb[256]; } Pal;

static int load_pal(const Py_buffer *pb, Pal *p) {
    if (pb->len < 3 || pb->len > 768 || pb->len % 3) {
        PyErr_SetString(PyExc_ValueError, "palette must hold 1 to 256 RGB colours");
        return -1;
    }
    const uint8_t *s = pb->buf;
    p->n = (int)(pb->len / 3);
    for (int i = 0; i < p->n; i++) {
        p->r[i] = s[3 * i]; p->g[i] = s[3 * i + 1]; p->b[i] = s[3 * i + 2];
        p->fr[i] = (float)p->r[i]; p->fg[i] = (float)p->g[i]; p->fb[i] = (float)p->b[i];
    }
    return 0;
}

/* 8 independent lanes, because compilers only vectorise the loop that way (also on plain SSE2). */
static inline float min_of(const float *d, int n) {
    float m[8] = {FLT_MAX, FLT_MAX, FLT_MAX, FLT_MAX, FLT_MAX, FLT_MAX, FLT_MAX, FLT_MAX};
    int i = 0;
    for (; i + 8 <= n; i += 8)
        for (int j = 0; j < 8; j++) m[j] = d[i + j] < m[j] ? d[i + j] : m[j];
    for (; i < n; i++) m[0] = d[i] < m[0] ? d[i] : m[0];
    for (int j = 1; j < 8; j++) m[0] = m[j] < m[0] ? m[j] : m[0];
    return m[0];
}

/* Floats hold these integer distances (< 2^24) exactly. */
static int nearest(const Pal *p, int r, int g, int b) {
    float d[256];
    const float fr = (float)r, fg = (float)g, fb = (float)b;
    const int n = p->n;
    for (int i = 0; i < n; i++) {
        float dr = p->fr[i] - fr, dg = p->fg[i] - fg, db = p->fb[i] - fb;
        d[i] = dr * dr + dg * dg + db * db;
    }
    const float m = min_of(d, n);
    int i = 0;
    while (d[i] != m) i++;
    return i;
}

/* Threads race to fill a slot, always with the same value. C11 makes a plain racing
 * write undefined, hence the relaxed atomics. */
static inline int lut_get(uint16_t *lut, const Pal *p, int r, int g, int b) {
    int key = ((r >> 2) << 12) | ((g >> 2) << 6) | (b >> 2);
    uint16_t v = __atomic_load_n(&lut[key], __ATOMIC_RELAXED);
    if (v >= (unsigned)p->n) {
        v = (uint16_t)nearest(p, (r & ~3) | 2, (g & ~3) | 2, (b & ~3) | 2);
        __atomic_store_n(&lut[key], v, __ATOMIC_RELAXED);
    }
    return v;
}

#define CSET 1024
typedef struct { uint32_t key[CSET]; uint8_t idx[CSET]; int n; } ColorSet;

static inline uint32_t chash(uint32_t c) { return (c * 2654435761u) >> 22; }

static int cset_add_if_room(ColorSet *s, uint32_t c, int cap) {
    uint32_t h = chash(c), k = c + 1;
    while (s->key[h]) {
        if (s->key[h] == k) return 1;
        h = (h + 1) & (CSET - 1);
    }
    if (s->n == cap) return 0;
    s->key[h] = k;
    s->idx[h] = (uint8_t)s->n++;
    return 1;
}

static int cset_find(const ColorSet *s, uint32_t c) {
    uint32_t h = chash(c), k = c + 1;
    while (s->key[h]) {
        if (s->key[h] == k) return s->idx[h];
        h = (h + 1) & (CSET - 1);
    }
    return -1;
}

static uint64_t gcd(uint64_t a, uint64_t b) {
    while (b) { uint64_t t = a % b; a = b; b = t; }
    return a;
}

static int cmp_u32(const void *a, const void *b) {
    uint32_t x = *(const uint32_t *)a, y = *(const uint32_t *)b;
    return (x > y) - (x < y);
}

typedef struct { int64_t n, r, g, b, q; } WuMoments;
typedef struct { int lo_excl[3], hi_incl[3]; double sse; } WuBox;

#define MI(r, g, b) (((r) * 33 + (g)) * 33 + (b))

static WuMoments vol(const WuMoments *m, const WuBox *x) {
    const int r0 = x->lo_excl[0], r1 = x->hi_incl[0], g0 = x->lo_excl[1], g1 = x->hi_incl[1], b0 = x->lo_excl[2], b1 = x->hi_incl[2];
    const WuMoments *a = &m[MI(r1, g1, b1)], *b = &m[MI(r1, g1, b0)], *c = &m[MI(r1, g0, b1)], *d = &m[MI(r1, g0, b0)];
    const WuMoments *e = &m[MI(r0, g1, b1)], *f = &m[MI(r0, g1, b0)], *g = &m[MI(r0, g0, b1)], *h = &m[MI(r0, g0, b0)];
    WuMoments v;
#define V(F) v.F = a->F - b->F - c->F + d->F - e->F + f->F + g->F - h->F
    V(n); V(r); V(g); V(b); V(q);
#undef V
    return v;
}

static double mom_sse(WuMoments v) {
    if (v.n == 0) return 0;
    return (double)v.q - ((double)v.r * v.r + (double)v.g * v.g + (double)v.b * v.b) / (double)v.n;
}

static double mom_tightness(WuMoments v) {
    return ((double)v.r * v.r + (double)v.g * v.g + (double)v.b * v.b) / (double)v.n;
}

static int wu_try_cut(const WuMoments *m, WuBox *x, WuBox *y) {
    WuMoments whole = vol(m, x);
    double best = -1;
    int bax = -1, bcut = 0;
    for (int ax = 0; ax < 3; ax++) {
        for (int cut = x->lo_excl[ax] + 1; cut < x->hi_incl[ax]; cut++) {
            WuBox l = *x;
            l.hi_incl[ax] = cut;
            WuMoments lv = vol(m, &l), rv;
            rv.n = whole.n - lv.n; rv.r = whole.r - lv.r; rv.g = whole.g - lv.g; rv.b = whole.b - lv.b;
            if (lv.n == 0 || rv.n == 0) continue;
            double s = mom_tightness(lv) + mom_tightness(rv);
            if (s > best) { best = s; bax = ax; bcut = cut; }
        }
    }
    if (bax < 0) return 0;
    *y = *x;
    x->hi_incl[bax] = bcut;
    y->lo_excl[bax] = bcut;
    x->sse = mom_sse(vol(m, x));
    y->sse = mom_sse(vol(m, y));
    return 1;
}

typedef struct { int n; uint8_t rgb[768]; int exact; int err; } PalOut;

static int exact_palette(const uint8_t **px, int nf, size_t npix, int k, ColorSet *cs, PalOut *o) {
    for (int f = 0; f < nf; f++) {
        const uint8_t *p = px[f];
        uint32_t prev = 0xFFFFFFFF;
        for (size_t i = 0; i < npix; i++, p += 3) {
            uint32_t c = ((uint32_t)p[0] << 16) | ((uint32_t)p[1] << 8) | p[2];
            if (c == prev) continue;
            prev = c;
            if (!cset_add_if_room(cs, c, k)) return 0;
        }
    }
    uint32_t cols[256];
    int n = 0;
    for (int i = 0; i < CSET; i++) if (cs->key[i]) cols[n++] = cs->key[i] - 1;
    qsort(cols, n, sizeof cols[0], cmp_u32);
    for (int i = 0; i < n; i++) {
        o->rgb[3 * i] = cols[i] >> 16; o->rgb[3 * i + 1] = (cols[i] >> 8) & 255; o->rgb[3 * i + 2] = cols[i] & 255;
    }
    o->n = n;
    return 1;
}

static uint64_t stride_through_every_column(uint64_t total, int w) {
    uint64_t stride = total / SAMPLE_PIXELS;
    if (stride < 1) stride = 1;
    while (gcd(stride, (uint64_t)w) != 1) stride++;
    return stride;
}

static void sample_histogram(const uint8_t **px, int nf, size_t npix, int w, WuMoments *hist) {
    const uint64_t stride = stride_through_every_column((uint64_t)npix * (uint64_t)nf, w);
    uint64_t j = 0;
    for (int f = 0; f < nf; f++, j -= npix) {
        for (; j < npix; j += stride) {
            const uint8_t *q = px[f] + 3 * j;
            int r = q[0], g = q[1], b = q[2];
            WuMoments *c = &hist[((r >> 3) << 10) | ((g >> 3) << 5) | (b >> 3)];
            c->n++; c->r += r; c->g += g; c->b += b; c->q += r * r + g * g + b * b;
        }
    }
}

static void accumulate_moments(const WuMoments *hist, WuMoments *m) {
    for (int r = 1; r <= 32; r++) {
        WuMoments area[33];
        memset(area, 0, sizeof area);
        for (int g = 1; g <= 32; g++) {
            WuMoments line = {0, 0, 0, 0, 0};
            for (int b = 1; b <= 32; b++) {
                const WuMoments *c = &hist[((r - 1) << 10) | ((g - 1) << 5) | (b - 1)];
                line.n += c->n; line.r += c->r; line.g += c->g; line.b += c->b; line.q += c->q;
                area[b].n += line.n; area[b].r += line.r; area[b].g += line.g; area[b].b += line.b; area[b].q += line.q;
                const WuMoments *u = &m[MI(r - 1, g, b)];
                WuMoments *d = &m[MI(r, g, b)];
                d->n = u->n + area[b].n; d->r = u->r + area[b].r; d->g = u->g + area[b].g;
                d->b = u->b + area[b].b; d->q = u->q + area[b].q;
            }
        }
    }
}

static int split_worst_boxes(const WuMoments *m, int k, WuBox *boxes) {
    int nb = 1;
    boxes[0] = (WuBox){{0, 0, 0}, {32, 32, 32}, 0};
    boxes[0].sse = mom_sse(vol(m, &boxes[0]));
    while (nb < k) {
        int pick = -1;
        double worst = 0;
        for (int i = 0; i < nb; i++) if (boxes[i].sse > worst) { worst = boxes[i].sse; pick = i; }
        if (pick < 0) break;
        if (!wu_try_cut(m, &boxes[pick], &boxes[nb])) { boxes[pick].sse = 0; continue; }
        nb++;
    }
    return nb;
}

static int drop_empty_bins(WuMoments *hist) {
    int nbins = 0;
    for (int i = 0; i < 32 * 32 * 32; i++) if (hist[i].n) hist[nbins++] = hist[i];
    return nbins;
}

static void kmeans(const WuMoments *bins, const float *mean, int nbins, int nb, float *cr, float *cg, float *cb) {
    for (int it = 0; it < KMEANS_ITERS; it++) {
        int64_t sr[256] = {0}, sg[256] = {0}, sb[256] = {0}, sn[256] = {0};
        for (int i = 0; i < nbins; i++) {
            const WuMoments *hb = &bins[i];
            const float r = mean[3 * i], g = mean[3 * i + 1], b = mean[3 * i + 2];
            float d[256];
            for (int c = 0; c < nb; c++) {
                float dr = cr[c] - r, dg = cg[c] - g, db = cb[c] - b;
                d[c] = dr * dr + dg * dg + db * db;
            }
            const float bd = min_of(d, nb);
            int best = 0;
            while (d[best] != bd) best++;
            sr[best] += hb->r; sg[best] += hb->g; sb[best] += hb->b; sn[best] += hb->n;
        }
        for (int c = 0; c < nb; c++) if (sn[c] > 0) {
            cr[c] = (float)((double)sr[c] / sn[c]); cg[c] = (float)((double)sg[c] / sn[c]);
            cb[c] = (float)((double)sb[c] / sn[c]);
        }
    }
}

static int fitted_palette(const uint8_t **px, int nf, size_t npix, int w, int k, PalOut *o) {
    WuMoments *hist = calloc(32 * 32 * 32, sizeof *hist), *m = calloc(33 * 33 * 33, sizeof *m);
    WuBox *boxes = malloc(sizeof(WuBox) * k);
    float *mean = NULL;
    int ok = 0;
    if (!hist || !m || !boxes) goto done;
    sample_histogram(px, nf, npix, w, hist);
    accumulate_moments(hist, m);
    const int nb = split_worst_boxes(m, k, boxes);
    float cr[256], cg[256], cb[256];
    for (int i = 0; i < nb; i++) {
        WuMoments v = vol(m, &boxes[i]);
        cr[i] = (float)((double)v.r / v.n); cg[i] = (float)((double)v.g / v.n); cb[i] = (float)((double)v.b / v.n);
    }
    const int nbins = drop_empty_bins(hist);
    mean = malloc(sizeof(float) * 3 * (size_t)nbins);
    if (!mean) goto done;
    for (int i = 0; i < nbins; i++) {
        mean[3 * i] = (float)((double)hist[i].r / hist[i].n);
        mean[3 * i + 1] = (float)((double)hist[i].g / hist[i].n);
        mean[3 * i + 2] = (float)((double)hist[i].b / hist[i].n);
    }
    kmeans(hist, mean, nbins, nb, cr, cg, cb);
    for (int i = 0; i < nb; i++) {
        o->rgb[3 * i] = (uint8_t)(cr[i] + 0.5f); o->rgb[3 * i + 1] = (uint8_t)(cg[i] + 0.5f);
        o->rgb[3 * i + 2] = (uint8_t)(cb[i] + 0.5f);
    }
    o->n = nb;
    ok = 1;
done:
    free(mean); free(hist); free(m); free(boxes);
    return ok;
}

static void build_palette(const uint8_t **px, int nf, size_t npix, int w, int k, PalOut *o) {
    ColorSet *cs = calloc(1, sizeof *cs);
    if (!cs) { o->err = 1; return; }
    o->exact = exact_palette(px, nf, npix, k, cs, o);
    free(cs);
    o->err = !o->exact && !fitted_palette(px, nf, npix, w, k, o);
}

static int check_size(Py_ssize_t w, Py_ssize_t h) {
    if (w < 1 || h < 1 || w > MAX_SIDE || h > MAX_SIDE) {
        PyErr_Format(PyExc_ValueError, "image size %zdx%zd is outside 1..%d", w, h, MAX_SIDE);
        return -1;
    }
    return 0;
}

static PyObject *py_palette(PyObject *self, PyObject *args) {
    PyObject *seq;
    Py_ssize_t w, h;
    int k;
    if (!PyArg_ParseTuple(args, "Onni", &seq, &w, &h, &k)) return NULL;
    if (check_size(w, h) < 0) return NULL;
    if (k < 1 || k > 256) { PyErr_SetString(PyExc_ValueError, "colours must be 1..256"); return NULL; }
    PyObject *fast = PySequence_Fast(seq, "frames must be a sequence of RGB buffers");
    if (!fast) return NULL;
    Py_ssize_t nf = PySequence_Fast_GET_SIZE(fast);
    if (nf < 1) { Py_DECREF(fast); PyErr_SetString(PyExc_ValueError, "no frames"); return NULL; }
    Py_buffer *bufs = calloc(nf, sizeof *bufs);
    const uint8_t **px = calloc(nf, sizeof *px);
    PyObject *res = NULL;
    Py_ssize_t got = 0;
    if (!bufs || !px) { PyErr_NoMemory(); goto done; }
    for (; got < nf; got++) {
        if (PyObject_GetBuffer(PySequence_Fast_GET_ITEM(fast, got), &bufs[got], PyBUF_SIMPLE) < 0) goto done;
        if ((uint64_t)bufs[got].len != (uint64_t)w * (uint64_t)h * 3) {
            PyBuffer_Release(&bufs[got]);
            PyErr_SetString(PyExc_ValueError, "frame buffer is not w*h*3 bytes");
            goto done;
        }
        px[got] = bufs[got].buf;
    }
    const size_t npix = (size_t)w * (size_t)h;
    PalOut o;
    Py_BEGIN_ALLOW_THREADS
    build_palette(px, (int)nf, npix, (int)w, k, &o);
    Py_END_ALLOW_THREADS
    if (o.err) { PyErr_NoMemory(); goto done; }
    res = Py_BuildValue("(y#O)", (const char *)o.rgb, (Py_ssize_t)o.n * 3, o.exact ? Py_True : Py_False);
done:
    for (Py_ssize_t i = 0; i < got; i++) PyBuffer_Release(&bufs[i]);
    free(bufs); free(px);
    Py_DECREF(fast);
    return res;
}

static PyObject *py_remap(PyObject *self, PyObject *args) {
    Py_buffer rgb, palb;
    Py_ssize_t w, h;
    if (!PyArg_ParseTuple(args, "y*nny*", &rgb, &w, &h, &palb)) return NULL;
    PyObject *out = NULL;
    Pal p;
    if (check_size(w, h) < 0 || load_pal(&palb, &p) < 0) goto done;
    if ((uint64_t)rgb.len != (uint64_t)w * (uint64_t)h * 3) { PyErr_SetString(PyExc_ValueError, "rgb buffer is not w*h*3 bytes"); goto done; }
    const size_t npix = (size_t)w * (size_t)h;
    out = PyBytes_FromStringAndSize(NULL, (Py_ssize_t)npix);
    ColorSet *cs = calloc(1, sizeof *cs);
    if (!out || !cs) { free(cs); Py_CLEAR(out); if (!PyErr_Occurred()) PyErr_NoMemory(); goto done; }
    uint8_t *o = (uint8_t *)PyBytes_AS_STRING(out);
    const uint8_t *s = rgb.buf;
    Py_BEGIN_ALLOW_THREADS
    for (int i = 0; i < p.n; i++) cset_add_if_room(cs, ((uint32_t)p.r[i] << 16) | ((uint32_t)p.g[i] << 8) | (uint32_t)p.b[i], 256);
    for (size_t i = 0; i < npix; i++, s += 3) {
        int k = cset_find(cs, ((uint32_t)s[0] << 16) | ((uint32_t)s[1] << 8) | s[2]);
        o[i] = (uint8_t)(k >= 0 ? k : nearest(&p, s[0], s[1], s[2]));
    }
    Py_END_ALLOW_THREADS
    free(cs);
done:
    PyBuffer_Release(&rgb); PyBuffer_Release(&palb);
    return out;
}

#define HBITS 14
#define HSIZE (1 << HBITS)
#define NONE 0xFFFF
#define GIF_MAX_CODES 4096

typedef struct { uint8_t *out; size_t pos, blk; int cnt; uint64_t acc; int nbits; } BitW;

static inline void put_byte(BitW *b, uint8_t v) {
    b->out[b->pos++] = v;
    if (++b->cnt == 255) { b->out[b->blk] = 255; b->blk = b->pos++; b->cnt = 0; }
}

static inline void emit(BitW *b, uint32_t code, int size) {  /* GIF packs codes LSB first */
    b->acc |= (uint64_t)code << b->nbits;
    b->nbits += size;
    while (b->nbits >= 8) { put_byte(b, (uint8_t)b->acc); b->acc >>= 8; b->nbits -= 8; }
}

typedef struct {
    BitW b;
    uint32_t clear, eoi, nxt, gen, prefix;
    int size, min, use_hash;
    uint32_t *keys;
    uint16_t *codes;
    uint16_t *first_child, *next_sibling;
    uint8_t *last_index;
} Lzw;

typedef struct { uint32_t keys[HSIZE]; uint16_t codes[HSIZE], first_child[GIF_MAX_CODES], next_sibling[GIF_MAX_CODES]; uint8_t last_index[GIF_MAX_CODES]; } LzwMem;

static void lzw_start(Lzw *z, int min, uint8_t *out, LzwMem *m, int children) {
    z->min = min; z->clear = 1u << min; z->eoi = z->clear + 1; z->nxt = z->eoi + 1; z->gen = 1;
    z->size = min + 1; z->keys = m->keys; z->codes = m->codes;
    z->first_child = children ? m->first_child : NULL; z->next_sibling = m->next_sibling; z->last_index = m->last_index;
    z->use_hash = !children;
    if (z->use_hash) memset(m->keys, 0, sizeof m->keys);
    if (children) memset(m->first_child, 0xFF, sizeof m->first_child);
    z->b = (BitW){out, 2, 1, 0, 0, 0};
    out[0] = (uint8_t)min;
    emit(&z->b, z->clear, z->size);
}

static inline int lzw_find_child(const Lzw *z, uint32_t c, uint32_t *free_slot) {
    const uint32_t key = (z->prefix << 8) | c, tag = (z->gen << 20) | key;
    uint32_t hp = (key * 2654435761u) >> (32 - HBITS), s;
    while (((s = z->keys[hp]) >> 20) == z->gen) {
        if (s == tag) return z->codes[hp];
        hp = (hp + 1) & (HSIZE - 1);
    }
    *free_slot = hp;
    return -1;
}

static inline void lzw_end_string(Lzw *z, uint32_t c, uint32_t slot) {
    emit(&z->b, z->prefix, z->size);
    const uint32_t code = z->nxt++;
    if (z->use_hash) { z->keys[slot] = (z->gen << 20) | (z->prefix << 8) | c; z->codes[slot] = (uint16_t)code; }
    if (z->first_child) { z->last_index[code] = (uint8_t)c; z->next_sibling[code] = z->first_child[z->prefix]; z->first_child[z->prefix] = (uint16_t)code; }
    if (z->nxt > (1u << z->size) && z->size < 12) z->size++;
    if (z->nxt == GIF_MAX_CODES) {
        emit(&z->b, z->clear, z->size);
        z->size = z->min + 1;
        z->nxt = z->eoi + 1;
        if (++z->gen == 4096) { if (z->use_hash) memset(z->keys, 0, sizeof *z->keys * HSIZE); z->gen = 1; }
        if (z->first_child) memset(z->first_child, 0xFF, sizeof *z->first_child * GIF_MAX_CODES);
    }
    z->prefix = c;
}

static size_t lzw_finish(Lzw *z) {
    BitW *b = &z->b;
    emit(b, z->prefix, z->size);
    /* a GIF decoder adds one more table entry on reading the last string, which may widen the next code */
    emit(b, z->eoi, (z->nxt == (1u << z->size) && z->size < 12) ? z->size + 1 : z->size);
    if (b->nbits) put_byte(b, (uint8_t)b->acc);
    if (b->cnt) { b->out[b->blk] = (uint8_t)b->cnt; b->out[b->pos++] = 0; }
    else { b->out[b->blk] = 0; b->pos = b->blk + 1; }
    return b->pos;
}

/* GIF codes are at most 12 bits: one per pixel, plus clears and a length byte per 255. */
static size_t lzw_max_bytes(size_t n) {
    size_t raw = (12 * (n + n / 3000 + 8)) / 8 + 8;
    return raw + raw / 255 + 16;
}

static size_t lzw_encode(const uint8_t *idx, size_t n, int min, uint8_t *out, LzwMem *m) {
    Lzw z;
    lzw_start(&z, min, out, m, 0);
    z.prefix = idx[0];
    if (z.prefix >= z.clear) return 0;
    for (size_t i = 1; i < n; i++) {
        const uint32_t c = idx[i];
        if (c >= z.clear) return 0;
        uint32_t slot;
        int code = lzw_find_child(&z, c, &slot);
        if (code >= 0) z.prefix = (uint32_t)code;
        else lzw_end_string(&z, c, slot);
    }
    return lzw_finish(&z);
}

static PyObject *py_lzw(PyObject *self, PyObject *args) {
    Py_buffer ib;
    int min;
    if (!PyArg_ParseTuple(args, "y*i", &ib, &min)) return NULL;
    PyObject *out = NULL;
    LzwMem *m = NULL;
    if (min < 2 || min > 8) { PyErr_SetString(PyExc_ValueError, "min code size must be 2..8"); goto done; }
    if (ib.len < 1) { PyErr_SetString(PyExc_ValueError, "no pixels"); goto done; }
    size_t n = (size_t)ib.len, cap = lzw_max_bytes(n);
    m = malloc(sizeof *m);
    if (!m || cap > (size_t)PY_SSIZE_T_MAX) { PyErr_NoMemory(); goto done; }
    out = PyBytes_FromStringAndSize(NULL, (Py_ssize_t)cap);
    if (!out) goto done;
    size_t len;
    Py_BEGIN_ALLOW_THREADS
    len = lzw_encode(ib.buf, n, min, (uint8_t *)PyBytes_AS_STRING(out), m);
    Py_END_ALLOW_THREADS
    if (!len) { Py_CLEAR(out); PyErr_SetString(PyExc_ValueError, "index too big for the min code size"); goto done; }
    _PyBytes_Resize(&out, (Py_ssize_t)len);
done:
    free(m);
    PyBuffer_Release(&ib);
    return out;
}

static inline int32_t dist2(const Pal *p, int k, const int v[3]) {
    int32_t dr = p->r[k] - v[0], dg = p->g[k] - v[1], db = p->b[k] - v[2];
    return dr * dr + dg * dg + db * db;
}

static inline int nearest_child_within(const Lzw *z, const Pal *p, int k, const int v[3], float lossy) {
    int code = -1;
    int32_t bd = -1;
    for (uint32_t ch = z->first_child[z->prefix]; ch != NONE; ch = z->next_sibling[ch]) {
        const int s = z->last_index[ch];
        if (s == k) return (int)ch;
        if (bd < 0) { const float lim = sqrtf((float)dist2(p, k, v)) + lossy; bd = (int32_t)(lim * lim) + 1; }
        const int32_t dc = dist2(p, s, v);
        if (dc < bd) { bd = dc; code = (int)ch; }
    }
    return code;
}

static inline int add_error(uint8_t c, int32_t err_x256) {
    const int t = c + ((err_x256 + 128) >> 8);
    return t < 0 ? 0 : t > 255 ? 255 : t;
}

static int encode_dither(const uint8_t *rgb, int w, int h, const Pal *p, uint16_t *lut, int min,
                         float lossy, int strength, uint8_t *out, size_t *len) {
    int32_t *row_err = calloc((size_t)(w + 2) * 3, sizeof *row_err), *next_err = calloc((size_t)(w + 2) * 3, sizeof *next_err);
    LzwMem *m = malloc(sizeof *m);
    if (!row_err || !next_err || !m) { free(row_err); free(next_err); free(m); return -1; }
    const int32_t to_right = 7 * strength, to_down_left = 3 * strength, to_down = 5 * strength, to_down_right = strength;
    Lzw z;
    lzw_start(&z, min, out, m, lossy > 0);
    for (int y = 0; y < h; y++) {
        const uint8_t *s = rgb + (size_t)y * w * 3;
        const int32_t *in = row_err + 3;
        int32_t *next = next_err + 3;
        int32_t right_r = 0, right_g = 0, right_b = 0, left_r = 0, left_g = 0, left_b = 0, below_r = 0, below_g = 0, below_b = 0;
        for (int x = 0; x < w; x++, s += 3, in += 3) {
            const int v[3] = {add_error(s[0], in[0] + right_r), add_error(s[1], in[1] + right_g), add_error(s[2], in[2] + right_b)};
            int k = lut_get(lut, p, v[0], v[1], v[2]);
            if (x == 0 && y == 0) {
                z.prefix = (uint32_t)k;
            } else {
                uint32_t slot = 0;
                int code;
                if (z.first_child) {
                    code = nearest_child_within(&z, p, k, v, lossy);
                    if (code >= 0) k = z.last_index[code];
                } else {
                    code = lzw_find_child(&z, (uint32_t)k, &slot);
                }
                if (code >= 0) z.prefix = (uint32_t)code;
                else lzw_end_string(&z, (uint32_t)k, slot);
            }
            const int32_t er = v[0] - p->r[k], eg = v[1] - p->g[k], eb = v[2] - p->b[k];
            right_r = to_right * er; right_g = to_right * eg; right_b = to_right * eb;
            int32_t *o = next + 3 * (x - 1);
            o[0] = left_r + to_down_left * er; o[1] = left_g + to_down_left * eg; o[2] = left_b + to_down_left * eb;
            left_r = below_r + to_down * er; left_g = below_g + to_down * eg; left_b = below_b + to_down * eb;
            below_r = to_down_right * er; below_g = to_down_right * eg; below_b = to_down_right * eb;
        }
        int32_t *o = next + 3 * (w - 1);
        o[0] = left_r; o[1] = left_g; o[2] = left_b;
        int32_t *tmp = row_err; row_err = next_err; next_err = tmp;
    }
    *len = lzw_finish(&z);
    free(row_err); free(next_err); free(m);
    return 0;
}

static PyObject *py_encode(PyObject *self, PyObject *args) {
    Py_buffer rgb, palb, lutb;
    Py_ssize_t w, h;
    int min, strength;
    double lossy;
    if (!PyArg_ParseTuple(args, "y*nny*w*idi", &rgb, &w, &h, &palb, &lutb, &min, &lossy, &strength)) return NULL;
    PyObject *out = NULL;
    Pal p;
    if (check_size(w, h) < 0 || load_pal(&palb, &p) < 0) goto done;
    if ((uint64_t)rgb.len != (uint64_t)w * (uint64_t)h * 3) { PyErr_SetString(PyExc_ValueError, "rgb buffer is not w*h*3 bytes"); goto done; }
    if (lutb.len != LUT_SIZE * 2 || ((uintptr_t)lutb.buf & 1)) { PyErr_SetString(PyExc_ValueError, "bad lut buffer"); goto done; }
    if (min < 2 || min > 8 || p.n > (1 << min)) { PyErr_SetString(PyExc_ValueError, "min code size doesn't fit the palette"); goto done; }
    if (!(lossy >= 0 && lossy <= 255)) { PyErr_SetString(PyExc_ValueError, "lossy must be 0..255"); goto done; }
    if (strength < 0 || strength > 16) { PyErr_SetString(PyExc_ValueError, "strength must be 0..16"); goto done; }
    out = PyBytes_FromStringAndSize(NULL, (Py_ssize_t)lzw_max_bytes((size_t)w * (size_t)h));
    if (!out) goto done;
    size_t len = 0;
    int err;
    Py_BEGIN_ALLOW_THREADS
    err = encode_dither(rgb.buf, (int)w, (int)h, &p, lutb.buf, min, (float)lossy, strength,
                        (uint8_t *)PyBytes_AS_STRING(out), &len);
    Py_END_ALLOW_THREADS
    if (err) { Py_CLEAR(out); PyErr_NoMemory(); goto done; }
    _PyBytes_Resize(&out, (Py_ssize_t)len);
done:
    PyBuffer_Release(&rgb); PyBuffer_Release(&palb); PyBuffer_Release(&lutb);
    return out;
}

#define OFF_FRAME (-2.0)
#define MATCH_MAX 4096
_Static_assert((uint64_t)MATCH_MAX * 255 * 255 <= UINT32_MAX, "a patch row's sums must fit in 32 bits");

static void zero_mean_ncc_grid(const uint8_t *ref, const uint8_t *oth, int w, int h, int x, int y, int size,
                       int dx0, int dy0, int rx, int ry, double *grid) {
    const double n = (double)size * size;
    int64_t sp = 0, spp = 0;
    for (int j = 0; j < size; j++)
        for (int i = 0; i < size; i++) {
            int64_t p = ref[(size_t)(y + j) * w + x + i];
            sp += p; spp += p * p;
        }
    const double pvar = (double)spp - (double)sp * sp / n;
    for (int gy = 0; gy <= 2 * ry; gy++)
        for (int gx = 0; gx <= 2 * rx; gx++) {
            const int ox = x + dx0 - rx + gx, oy = y + dy0 - ry + gy;
            double *g = &grid[(size_t)gy * (2 * rx + 1) + gx];
            if (ox < 0 || oy < 0 || ox + size > w || oy + size > h) { *g = OFF_FRAME; continue; }
            int64_t sq = 0, sqq = 0, spq = 0;
            for (int j = 0; j < size; j++) {
                const uint8_t *pr = ref + (size_t)(y + j) * w + x, *qr = oth + (size_t)(oy + j) * w + ox;
                uint32_t rq = 0, rqq = 0, rpq = 0;
                for (int i = 0; i < size; i++) {
                    const uint32_t p = pr[i], q = qr[i];
                    rq += q; rqq += q * q; rpq += p * q;
                }
                sq += rq; sqq += rqq; spq += rpq;
            }
            const double qvar = (double)sqq - (double)sq * sq / n, cov = (double)spq - (double)sp * sq / n;
            *g = (pvar <= 0 || qvar <= 0) ? 0.0 : cov / sqrt(pvar * qvar);
        }
}

static PyObject *py_match(PyObject *self, PyObject *args) {
    Py_buffer rb, ob;
    Py_ssize_t w, h, x, y, size, dx0, dy0, rx, ry;
    if (!PyArg_ParseTuple(args, "y*y*nnnnnnnnn", &rb, &ob, &w, &h, &x, &y, &size, &dx0, &dy0, &rx, &ry)) return NULL;
    PyObject *res = NULL;
    double *grid = NULL;
    if (check_size(w, h) < 0) goto done;
    if ((uint64_t)rb.len != (uint64_t)w * (uint64_t)h || (uint64_t)ob.len != (uint64_t)w * (uint64_t)h) {
        PyErr_SetString(PyExc_ValueError, "luma buffers must be w*h bytes"); goto done;
    }
    if (size < 2 || size > MATCH_MAX || x < 0 || y < 0 || x + size > w || y + size > h) {
        PyErr_SetString(PyExc_ValueError, "the patch must lie inside the frame"); goto done;
    }
    if (rx < 0 || ry < 0 || rx > MAX_SIDE || ry > MAX_SIDE || dx0 < -MAX_SIDE || dx0 > MAX_SIDE ||
        dy0 < -MAX_SIDE || dy0 > MAX_SIDE) {
        PyErr_SetString(PyExc_ValueError, "search window out of range"); goto done;
    }
    if (rx > w) rx = w;
    if (ry > h) ry = h;
    const int gw = (int)(2 * rx + 1), gh = (int)(2 * ry + 1);
    grid = malloc(sizeof *grid * (size_t)gw * (size_t)gh);
    if (!grid) { PyErr_NoMemory(); goto done; }
    int bx = -1, by = -1, borders_off_frame = 0;
    double best = -1.0, second = -1.0;
    Py_BEGIN_ALLOW_THREADS
    zero_mean_ncc_grid(rb.buf, ob.buf, (int)w, (int)h, (int)x, (int)y, (int)size, (int)dx0, (int)dy0, (int)rx, (int)ry, grid);
    for (int gy = 0; gy < gh; gy++)
        for (int gx = 0; gx < gw; gx++) {
            const double s = grid[(size_t)gy * gw + gx];
            if (s > OFF_FRAME && (bx < 0 || s > best)) { best = s; bx = gx; by = gy; }
        }
    if (bx >= 0) {
        const int nb[4][2] = {{-1, 0}, {1, 0}, {0, -1}, {0, 1}};
        for (int k = 0; k < 4; k++) {
            const int gx = bx + nb[k][0], gy = by + nb[k][1];
            if (gx >= 0 && gy >= 0 && gx < gw && gy < gh && grid[(size_t)gy * gw + gx] <= OFF_FRAME) borders_off_frame = 1;
        }
        const int rad = size / 4 > 2 ? (int)(size / 4) : 2;
        for (int gy = 0; gy < gh; gy++)
            for (int gx = 0; gx < gw; gx++) {
                const double s = grid[(size_t)gy * gw + gx];
                const int far = abs(gx - bx) > rad || abs(gy - by) > rad;
                if (far && s > OFF_FRAME && s > second) second = s;
            }
    }
    Py_END_ALLOW_THREADS
    if (bx < 0) res = Py_BuildValue("(nnddO)", dx0, dy0, -1.0, -1.0, Py_True);
    else res = Py_BuildValue("(nnddO)", dx0 - rx + bx, dy0 - ry + by, best, second, borders_off_frame ? Py_True : Py_False);
done:
    free(grid);
    PyBuffer_Release(&rb); PyBuffer_Release(&ob);
    return res;
}

static PyMethodDef methods[] = {
    {"palette", py_palette, METH_VARARGS,
     "palette(frames, w, h, k) -> (rgb bytes, exact). One shared palette of <= k colours."},
    {"encode", py_encode, METH_VARARGS,
     "encode(rgb, w, h, palette, lut, min_code_size, lossy, strength) -> GIF image data.\n"
     "Dithers (error x strength/16) and LZW-encodes in one pass; lossy > 0 trades error for size.\n"
     "lut: LUT_SIZE uint16 slots, shared by the frames of one palette; start each palette with all 0xFFFF (empty)."},
    {"remap", py_remap, METH_VARARGS,
     "remap(rgb, w, h, palette) -> index bytes, for a palette holding every colour (else nearest)."},
    {"match", py_match, METH_VARARGS,
     "match(ref, other, w, h, x, y, size, dx0, dy0, rx, ry) -> (dx, dy, best, second, edge).\n"
     "Where the size x size luma patch at (x, y) in ref sits in other, searching\n"
     "dx0 +- rx, dy0 +- ry; scores are zero-mean NCC, second = best score away from the peak,\n"
     "edge = the best spot borders offsets where the patch would leave the frame."},
    {"lzw", py_lzw, METH_VARARGS,
     "lzw(indices, min_code_size) -> GIF image data (code size, sub-blocks, terminator)."},
    {NULL, NULL, 0, NULL},
};

static struct PyModuleDef mod = {PyModuleDef_HEAD_INIT, .m_name = "_giffy", .m_size = -1, .m_methods = methods};

PyMODINIT_FUNC PyInit__giffy(void) {
    PyObject *m = PyModule_Create(&mod);
    if (m && PyModule_AddIntConstant(m, "LUT_SIZE", LUT_SIZE) < 0) { Py_DECREF(m); return NULL; }
    return m;
}
