/*
 * Copyright (c) 2026 Cloudflare, Inc.
 * Licensed under the Apache 2.0 license found in the LICENSE file or at:
 * https://opensource.org/licenses/Apache-2.0
 */

// A QEMU plugin that writes down which blocks of machine code a program runs between
// close(987654) and close(987655), how often, and in which order. `trace.mjs` reads the file.
// Arguments: out=FILE, and max=N, the number of steps for which there is room.

#include <inttypes.h>
#include <qemu-plugin.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

enum {
  CLOSE_SYSCALL = 3,
  BEGIN_MARK = 987654,
  END_MARK = 987655,
  // The order is kept in windows of this many blocks.
  WINDOW = 32768,
};
// Stands in front of each window. No block has this number.
static const uint32_t WINDOW_MARK = 0xFFFFFFFF;

typedef struct Block {
  uint64_t address;
  uint64_t times;
  uint32_t number;
  uint32_t length;
  uint16_t offsets[];
} Block;

QEMU_PLUGIN_EXPORT int qemu_plugin_version = QEMU_PLUGIN_VERSION;

static FILE *out;
static bool active;
static qemu_plugin_u64 counting;

static Block **used;
static uint32_t used_length, used_capacity;

static uint32_t *steps;
static uint64_t steps_length, steps_capacity = 4000000;
static uint64_t windows_seen, windows_stride;
static uint32_t in_window;
static bool keeping;

// Windows are spread evenly over the run. When there is no more room, every other one goes, and
// from then on only half as many are kept.
static void begin_window(void) {
  keeping = windows_seen % windows_stride == 0;
  if (keeping && steps_length + WINDOW + 1 > steps_capacity) {
    const uint64_t size = WINDOW + 1;
    const uint64_t count = steps_length / size;
    for (uint64_t i = 0; 2 * i < count; i++) {
      memmove(steps + i * size, steps + 2 * i * size, size * sizeof *steps);
    }
    steps_length = (count + 1) / 2 * size;
    windows_stride *= 2;
    keeping = windows_seen % windows_stride == 0;
  }
  if (keeping) steps[steps_length++] = WINDOW_MARK;
  windows_seen++;
}

static void remember(Block *block) {
  if (used_length == used_capacity) {
    used_capacity = used_capacity ? used_capacity * 2 : 4096;
    used = realloc(used, used_capacity * sizeof *used);
    if (!used) abort();
  }
  block->number = used_length;
  used[used_length++] = block;
}

static void on_block(unsigned int cpu, void *data) {
  Block *block = data;
  if (block->times++ == 0) remember(block);
  if (in_window == 0) begin_window();
  if (keeping) steps[steps_length++] = block->number;
  if (++in_window == WINDOW) in_window = 0;
}

static void on_translate(struct qemu_plugin_tb *tb, void *data) {
  const size_t length = qemu_plugin_tb_n_insns(tb);
  Block *block = calloc(1, sizeof *block + length * sizeof block->offsets[0]);
  if (!block) abort();
  block->address = qemu_plugin_tb_vaddr(tb);
  block->length = length;
  for (size_t i = 0; i < length; i++) {
    const uint64_t address = qemu_plugin_insn_vaddr(qemu_plugin_tb_get_insn(tb, i));
    block->offsets[i] = address - block->address;
  }
  qemu_plugin_register_vcpu_tb_exec_cond_cb(tb, on_block, QEMU_PLUGIN_CB_NO_REGS,
                                            QEMU_PLUGIN_COND_NE, counting, 0, block);
}

static void begin(unsigned int cpu) {
  active = true;
  for (uint32_t i = 0; i < used_length; i++) used[i]->times = 0;
  used_length = 0;
  steps_length = 0;
  windows_seen = 0;
  windows_stride = 1;
  in_window = 0;
  qemu_plugin_u64_set(counting, cpu, 1);
}

static void put(const void *data, size_t size, size_t count) {
  if (fwrite(data, size, count, out) != count) abort();
}

static void end(unsigned int cpu) {
  active = false;
  qemu_plugin_u64_set(counting, cpu, 0);
  put("BLKS", 1, 4);
  put(&used_length, sizeof used_length, 1);
  for (uint32_t i = 0; i < used_length; i++) {
    const Block *block = used[i];
    put(&block->address, sizeof block->address, 1);
    put(&block->times, sizeof block->times, 1);
    put(&block->length, sizeof block->length, 1);
    put(block->offsets, sizeof block->offsets[0], block->length);
  }
  put(&steps_length, sizeof steps_length, 1);
  put(steps, sizeof *steps, steps_length);
  fflush(out);
}

static void on_syscall(unsigned int cpu, int64_t number, uint64_t a1, uint64_t a2, uint64_t a3,
                       uint64_t a4, uint64_t a5, uint64_t a6, uint64_t a7, uint64_t a8,
                       void *data) {
  if (number != CLOSE_SYSCALL) return;
  if ((uint32_t)a1 == BEGIN_MARK && !active) begin(cpu);
  if ((uint32_t)a1 == END_MARK && active) end(cpu);
}

QEMU_PLUGIN_EXPORT int qemu_plugin_install(qemu_plugin_id_t id, const qemu_info_t *info, int argc,
                                           char **argv) {
  for (int i = 0; i < argc; i++) {
    if (strncmp(argv[i], "out=", 4) == 0) out = fopen(argv[i] + 4, "wb");
    if (strncmp(argv[i], "max=", 4) == 0) steps_capacity = strtoull(argv[i] + 4, NULL, 10);
  }
  if (steps_capacity < 2 * (WINDOW + 1)) steps_capacity = 2 * (WINDOW + 1);
  steps = malloc(steps_capacity * sizeof *steps);
  if (!out || !steps) return 1;
  counting = qemu_plugin_scoreboard_u64(qemu_plugin_scoreboard_new(sizeof(uint64_t)));
  qemu_plugin_register_vcpu_tb_trans_cb(id, on_translate, NULL);
  qemu_plugin_register_vcpu_syscall_cb(id, on_syscall, NULL);
  return 0;
}
