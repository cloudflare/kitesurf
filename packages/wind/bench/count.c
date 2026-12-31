/*
 * Copyright (c) 2026 Cloudflare, Inc.
 * Licensed under the Apache 2.0 license found in the LICENSE file or at:
 * https://opensource.org/licenses/Apache-2.0
 */

// count <json-file> <command> [args...]: run a command and report its retired instructions.
// The child waits until the event is open, and inherit counts the threads Node starts.

#define _GNU_SOURCE
#include <errno.h>
#include <linux/perf_event.h>
#include <signal.h>
#include <stdio.h>
#include <string.h>
#include <sys/syscall.h>
#include <sys/wait.h>
#include <unistd.h>

static int open_instructions(pid_t pid) {
  struct perf_event_attr attr;
  memset(&attr, 0, sizeof attr);
  attr.size = sizeof attr;
  attr.type = PERF_TYPE_HARDWARE;
  attr.config = PERF_COUNT_HW_INSTRUCTIONS;
  attr.disabled = 1;
  attr.inherit = 1;
  attr.enable_on_exec = 1;
  attr.exclude_kernel = 1;
  attr.exclude_hv = 1;
  attr.read_format = PERF_FORMAT_TOTAL_TIME_ENABLED | PERF_FORMAT_TOTAL_TIME_RUNNING;
  return (int)syscall(SYS_perf_event_open, &attr, pid, -1, -1, 0);
}

static void write_json(const char *path, const char *body) {
  FILE *f = fopen(path, "w");
  if (!f) { perror("count: json"); return; }
  fprintf(f, "%s\n", body);
  fclose(f);
}

int main(int argc, char **argv) {
  if (argc < 3) { fputs("usage: count <json> <command> [args...]\n", stderr); return 2; }
  const char *json_path = argv[1];
  int gate[2];
  if (pipe(gate) != 0) { perror("count: pipe"); return 2; }
  pid_t pid = fork();
  if (pid < 0) { perror("count: fork"); return 2; }
  if (pid == 0) {
    close(gate[1]);
    char byte;
    if (read(gate[0], &byte, 1) != 1) _exit(126);
    close(gate[0]);
    execvp(argv[2], &argv[2]);
    fprintf(stderr, "count: exec %s: %s\n", argv[2], strerror(errno));
    _exit(127);
  }
  close(gate[0]);
  int fd = open_instructions(pid);
  char body[192];
  if (fd < 0) {
    snprintf(body, sizeof body, "{\"unavailable\":\"perf_event_open: %s (errno %d)\"}",
             strerror(errno), errno);
    write_json(json_path, body);
  }
  char go = 1;
  if (write(gate[1], &go, 1) != 1) {}
  close(gate[1]);
  int status = 0;
  while (waitpid(pid, &status, 0) < 0) {
    if (errno != EINTR) return 2;
  }
  if (fd >= 0) {
    unsigned long long raw[3] = {0, 0, 0};
    ssize_t n = read(fd, raw, sizeof raw);
    close(fd);
    if (n == (ssize_t)sizeof raw) {
      snprintf(body, sizeof body, "{\"instructions\":%llu,\"enabled\":%llu,\"running\":%llu}",
               raw[0], raw[1], raw[2]);
      write_json(json_path, body);
    } else write_json(json_path, "{\"unavailable\":\"read: counter unreadable\"}");
  }
  if (WIFEXITED(status)) return WEXITSTATUS(status);
  if (WIFSIGNALED(status)) {
    int sig = WTERMSIG(status);
    signal(sig, SIG_DFL);
    raise(sig);
    return 128 + sig;
  }
  return 1;
}
