// Flat C interface over LibRaw for astro-app.
//
// Rust never touches LibRaw's structs directly: their layout differs between platforms and
// LibRaw versions. Everything crosses the boundary as the fixed-width `astro_raw_info` below,
// and no C++ exception may escape into Rust.

#include "libraw/libraw.h"

#include <cstdint>
#include <cstdio>
#include <cstring>
#include <ctime>
#include <new>

extern "C" {

typedef struct astro_raw_info {
  int32_t raw_width;
  int32_t raw_height;
  int32_t width;  // visible area
  int32_t height;
  int32_t top_margin;
  int32_t left_margin;
  int32_t is_bayer;    // 1 when raw_image holds a 2x2 Bayer mosaic
  char pattern[8];     // "RGGB" etc. for the visible area's top-left, NUL-terminated
  uint32_t black;      // common black level (ADU)
  uint32_t cblack[4];  // additional per-channel black (R, G, B, G2)
  uint32_t maximum;    // saturation level (ADU)
  uint32_t raw_bps;    // bits per sample
  float iso_speed;
  float shutter;       // seconds
  float aperture;      // f-number
  float focal_len;     // mm
  float sensor_temperature;  // degC, < -273 when unknown
  float camera_temperature;  // degC, < -273 when unknown
  int64_t timestamp;   // EXIF DateTimeOriginal converted with mktime (camera clock)
  char date_local[32]; // camera wall-clock time "YYYY-MM-DDTHH:MM:SS", empty when unknown
  char make[64];
  char model[64];
  int32_t flip;        // EXIF orientation as decoded by LibRaw (raw data itself is not rotated)
} astro_raw_info;

void *astro_raw_new() {
  try {
    return new (std::nothrow) LibRaw(LIBRAW_OPTIONS_NONE);
  } catch (...) {
    return nullptr;
  }
}

void astro_raw_free(void *h) {
  try {
    delete static_cast<LibRaw *>(h);
  } catch (...) {
  }
}

// `buf` must stay alive until astro_raw_free: LibRaw reads from it lazily during unpack.
int astro_raw_open_buffer(void *h, const void *buf, size_t len) {
  try {
    return static_cast<LibRaw *>(h)->open_buffer(buf, len);
  } catch (...) {
    return LIBRAW_UNSPECIFIED_ERROR;
  }
}

int astro_raw_unpack(void *h) {
  try {
    return static_cast<LibRaw *>(h)->unpack();
  } catch (...) {
    return LIBRAW_UNSPECIFIED_ERROR;
  }
}

static void copy_str(char *dst, size_t cap, const char *src) {
  std::strncpy(dst, src ? src : "", cap - 1);
  dst[cap - 1] = '\0';
}

int astro_raw_get_info(void *h, astro_raw_info *out) {
  try {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_data_t &d = lr->imgdata;
    std::memset(out, 0, sizeof(*out));
    out->raw_width = d.sizes.raw_width;
    out->raw_height = d.sizes.raw_height;
    out->width = d.sizes.width;
    out->height = d.sizes.height;
    out->top_margin = d.sizes.top_margin;
    out->left_margin = d.sizes.left_margin;
    out->flip = d.sizes.flip;
    out->is_bayer = (d.rawdata.raw_image != nullptr && d.idata.filters != 0 && d.idata.filters != 9 &&
                     d.idata.colors == 3)
                        ? 1
                        : 0;
    if (out->is_bayer) {
      for (int i = 0; i < 4; i++) {
        int c = lr->COLOR(i / 2, i % 2);
        char ch = (c >= 0 && c < 4) ? d.idata.cdesc[c] : '?';
        out->pattern[i] = ch;
      }
      out->pattern[4] = '\0';
    }
    out->black = d.color.black;
    for (int i = 0; i < 4; i++) out->cblack[i] = d.color.cblack[i];
    out->maximum = d.color.maximum;
    out->raw_bps = d.color.raw_bps;
    out->iso_speed = d.other.iso_speed;
    out->shutter = d.other.shutter;
    out->aperture = d.other.aperture;
    out->focal_len = d.other.focal_len;
    out->sensor_temperature = d.makernotes.common.SensorTemperature;
    out->camera_temperature = d.makernotes.common.CameraTemperature;
    out->timestamp = static_cast<int64_t>(d.other.timestamp);
    if (d.other.timestamp > 0) {
      // LibRaw turned the EXIF wall-clock fields into an epoch with mktime (local zone);
      // localtime() on the same machine recovers the camera's wall-clock fields.
      std::time_t ts = d.other.timestamp;
      std::tm tmv{};
#ifdef _WIN32
      bool ok = localtime_s(&tmv, &ts) == 0;
#else
      bool ok = localtime_r(&ts, &tmv) != nullptr;
#endif
      if (ok) std::strftime(out->date_local, sizeof(out->date_local), "%Y-%m-%dT%H:%M:%S", &tmv);
    }
    copy_str(out->make, sizeof(out->make), d.idata.make);
    copy_str(out->model, sizeof(out->model), d.idata.model);
    return LIBRAW_SUCCESS;
  } catch (...) {
    return LIBRAW_UNSPECIFIED_ERROR;
  }
}

// Copy the visible CFA area (width*height samples, row-major, top row first).
// Returns 0, -1 when the file has no Bayer mosaic, -2 when `out` is too small.
int astro_raw_copy_visible(void *h, uint16_t *out, size_t out_len) {
  try {
    LibRaw *lr = static_cast<LibRaw *>(h);
    const libraw_data_t &d = lr->imgdata;
    const unsigned short *raw = d.rawdata.raw_image;
    if (raw == nullptr) return -1;
    const size_t w = d.sizes.width, rows = d.sizes.height;
    if (out_len < w * rows) return -2;
    const size_t pitch = d.sizes.raw_pitch / 2;
    for (size_t r = 0; r < rows; r++) {
      const unsigned short *src = raw + (r + d.sizes.top_margin) * pitch + d.sizes.left_margin;
      std::memcpy(out + r * w, src, w * sizeof(uint16_t));
    }
    return 0;
  } catch (...) {
    return LIBRAW_UNSPECIFIED_ERROR;
  }
}

const char *astro_raw_strerror(int code) { return libraw_strerror(code); }

const char *astro_raw_version() { return LibRaw::version(); }

}  // extern "C"
