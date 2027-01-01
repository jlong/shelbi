// Log every process a program starts (macOS, `DYLD_INSERT_LIBRARIES`).
//
// `scripts/perf/check.sh` compiles this into its sandbox and loads it into
// the sandboxed hub and app, so a scenario can count child-process starts:
// the class of regression `hub-idle-cpu` fixed (a `cat` per marker file per
// poll tick). Each start appends one line to $SHELBI_SPAWNLOG:
//
//   spawn <pid> <thread name> <program>   (a successful posix_spawn[p])
//   fork <pid> <thread name> -             (a fork, in the parent)
//   exec <pid> <thread name> <program>     (an execve about to run)
//
// `<pid>` is the starting process; the check counts only the lines of the
// process it measures, since the variable reaches that process's children
// too (system binaries drop it: SIP strips DYLD_ variables for them). A
// `loaded <pid> <program>` line on load says the interposer is in, so a
// count of zero can be told apart from a build that refused it (a hardened
// runtime ignores DYLD_INSERT_LIBRARIES).
//
// cc -dynamiclib -O2 -o spawnlog.dylib spawnlog.c

#include <crt_externs.h>
#include <fcntl.h>
#include <mach-o/dyld.h>
#include <pthread.h>
#include <spawn.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#define DYLD_INTERPOSE(_replacement, _replacee)                                \
  __attribute__((used)) static struct {                                        \
    const void *replacement;                                                   \
    const void *replacee;                                                      \
  } _interpose_##_replacee __attribute__((section("__DATA,__interpose"))) = {   \
      (const void *)(unsigned long)&_replacement,                              \
      (const void *)(unsigned long)&_replacee};

static void log_line(const char *kind, const char *what) {
  const char *path = getenv("SHELBI_SPAWNLOG");
  if (!path || !*path) return;
  char thread[64] = "-";
  pthread_getname_np(pthread_self(), thread, sizeof thread);
  if (!thread[0]) strcpy(thread, "-");
  for (char *c = thread; *c; c++)
    if (*c == ' ') *c = '_';
  char line[1200];
  int n = snprintf(line, sizeof line, "%s %d %s %s\n", kind, (int)getpid(),
                   thread, what ? what : "?");
  if (n <= 0) return;
  if (n > (int)sizeof line) n = sizeof line;
  int fd = open(path, O_WRONLY | O_APPEND | O_CREAT | O_CLOEXEC, 0644);
  if (fd < 0) return;
  (void)!write(fd, line, (size_t)n);  // one O_APPEND write: atomic
  close(fd);
}

// Calls made while one is already in progress on this thread (libc's own
// PATH search inside posix_spawnp) aren't starts of their own.
static __thread int depth;

static int my_posix_spawn(pid_t *pid, const char *path,
                          const posix_spawn_file_actions_t *fa,
                          const posix_spawnattr_t *attr, char *const argv[],
                          char *const envp[]) {
  int top = depth++ == 0;
  int rc = posix_spawn(pid, path, fa, attr, argv, envp);
  depth--;
  if (top && rc == 0) log_line("spawn", path);
  return rc;
}

static int my_posix_spawnp(pid_t *pid, const char *file,
                           const posix_spawn_file_actions_t *fa,
                           const posix_spawnattr_t *attr, char *const argv[],
                           char *const envp[]) {
  int top = depth++ == 0;
  int rc = posix_spawnp(pid, file, fa, attr, argv, envp);
  depth--;
  if (top && rc == 0) log_line("spawn", file);
  return rc;
}

// A fork (std's path when posix_spawn can't do what a Command asks) is a
// start in the parent; the child's exec logs under the child's own pid.
static pid_t my_fork(void) {
  pid_t child = fork();
  if (child > 0) log_line("fork", "-");
  return child;
}

static int my_execve(const char *path, char *const argv[], char *const envp[]) {
  if (depth == 0) log_line("exec", path);
  return execve(path, argv, envp);
}

DYLD_INTERPOSE(my_posix_spawn, posix_spawn)
DYLD_INTERPOSE(my_posix_spawnp, posix_spawnp)
DYLD_INTERPOSE(my_fork, fork)
DYLD_INTERPOSE(my_execve, execve)

__attribute__((constructor)) static void loaded(void) {
  char exe[1024];
  uint32_t size = sizeof exe;
  if (_NSGetExecutablePath(exe, &size) != 0) strcpy(exe, "?");
  log_line("loaded", exe);
}
