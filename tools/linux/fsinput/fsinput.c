// reads commands from stdin: m X Y | d | u | c (click) | k CODE | s DX DY? | w MS ; talks org_kde_kwin_fake_input
#include <stdio.h>
#include <string.h>
#include <stdlib.h>
#include <unistd.h>
#include <wayland-client.h>
#include "fake-input-client.h"
static struct org_kde_kwin_fake_input *fi;
static void reg(void *d, struct wl_registry *r, uint32_t name, const char *iface, uint32_t v) {
  if (!strcmp(iface, "org_kde_kwin_fake_input")) fi = wl_registry_bind(r, name, &org_kde_kwin_fake_input_interface, v < 5 ? v : 5);
}
static void rm(void *d, struct wl_registry *r, uint32_t n) {}
static const struct wl_registry_listener rl = { reg, rm };
static int kc(char ch, int *shift) {
  const char *rows[] = {"qwertyuiop","asdfghjkl","zxcvbnm"}; int base[] = {16,30,44}; *shift = 0;
  if (ch >= 'A' && ch <= 'Z') { *shift = 1; ch += 32; }
  for (int r = 0; r < 3; r++) for (int i = 0; rows[r][i]; i++) if (rows[r][i] == ch) return base[r] + i;
  if (ch >= '1' && ch <= '9') return 2 + (ch - '1'); if (ch == '0') return 11; if (ch == ' ') return 57; if (ch == '-') return 12; if (ch == '.') return 52; if (ch == '/') return 53;
  return 0;
}
int main(void) {
  const char *xr = getenv("XDG_RUNTIME_DIR");
  if (xr && strncmp(xr, "/run/user/", 10) == 0) { fprintf(stderr, "refusing: user session\n"); return 2; }
  struct wl_display *dpy = wl_display_connect(NULL);
  if (!dpy) { fprintf(stderr, "no display\n"); return 1; }
  struct wl_registry *r = wl_display_get_registry(dpy);
  wl_registry_add_listener(r, &rl, NULL);
  wl_display_roundtrip(dpy);
  if (!fi) { fprintf(stderr, "no fake_input global\n"); return 2; }
  org_kde_kwin_fake_input_authenticate(fi, "fsshots", "reference screenshots");
  wl_display_roundtrip(dpy);
  char line[256];
  while (fgets(line, sizeof line, stdin)) {
    double a, b; unsigned c; char op = line[0];
    if (op == 'm' && sscanf(line + 1, "%lf %lf", &a, &b) == 2) org_kde_kwin_fake_input_pointer_motion_absolute(fi, wl_fixed_from_double(a), wl_fixed_from_double(b));
    else if (op == 'd') org_kde_kwin_fake_input_button(fi, 0x110, 1);
    else if (op == 'u') org_kde_kwin_fake_input_button(fi, 0x110, 0);
    else if (op == 'r') { org_kde_kwin_fake_input_button(fi, 0x111, 1); wl_display_flush(dpy); usleep(30000); org_kde_kwin_fake_input_button(fi, 0x111, 0); }
    else if (op == 'c') { org_kde_kwin_fake_input_button(fi, 0x110, 1); wl_display_flush(dpy); usleep(40000); org_kde_kwin_fake_input_button(fi, 0x110, 0); }
    else if (op == 'k' && sscanf(line + 1, "%u", &c) == 1) { org_kde_kwin_fake_input_keyboard_key(fi, c, 1); wl_display_flush(dpy); usleep(30000); org_kde_kwin_fake_input_keyboard_key(fi, c, 0); }
    else if (op == 'a' && sscanf(line + 1, "%lf", &a) == 1) org_kde_kwin_fake_input_axis(fi, 0, wl_fixed_from_double(a));
    else if (op == 'h' && sscanf(line + 1, "%lf", &a) == 1) org_kde_kwin_fake_input_axis(fi, 1, wl_fixed_from_double(a));
    else if (op == 't') { for (char *q = line + 2; *q && *q != '\n'; q++) { int sh, k = kc(*q, &sh); if (!k) continue; if (sh) org_kde_kwin_fake_input_keyboard_key(fi, 42, 1); org_kde_kwin_fake_input_keyboard_key(fi, k, 1); wl_display_flush(dpy); usleep(25000); org_kde_kwin_fake_input_keyboard_key(fi, k, 0); if (sh) org_kde_kwin_fake_input_keyboard_key(fi, 42, 0); wl_display_flush(dpy); usleep(25000); } }
    else if (op == 'w' && sscanf(line + 1, "%lf", &a) == 1) usleep((useconds_t)(a * 1000));
    wl_display_flush(dpy);
    wl_display_roundtrip(dpy);
    printf("ok\n"); fflush(stdout);
  }
  return 0;
}
