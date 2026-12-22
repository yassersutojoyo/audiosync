/*
 * What PipeWire asks each of AudioSync's output streams for, for the rows of
 * system_volume_proof.py that count stalls. Loaded into the app by the
 * dynamic linker, on a CI runner only:
 *
 *   cc -shared -fPIC -O2 -o pulls.so scripts/stranger/linux_pulls.c $(pkg-config --cflags libpipewire-0.3)
 *   PULLS=<file> LD_PRELOAD=$PWD/pulls.so audiosync
 *
 * Writes "<stream> <buffers so far> <frames asked for>" at a stream's first
 * buffer and at each one that asks for another number of frames.
 */
#define _GNU_SOURCE
#include <dlfcn.h>
#include <fcntl.h>
#include <inttypes.h>
#include <pthread.h>
#include <stdio.h>
#include <stdlib.h>
#include <unistd.h>

#include <pipewire/pipewire.h>

#define STREAMS 256
/* A resampler may ask for another number of frames each time. */
#define MOST_LINES 1000

static struct entry {
	struct pw_stream *stream;
	char name[32];
	uint64_t buffers, frames;
	int lines;
} entries[STREAMS];
static pthread_mutex_t opening = PTHREAD_MUTEX_INITIALIZER;
static int out = -1;
static int (*connect_stream)(struct pw_stream *, enum pw_direction, uint32_t, enum pw_stream_flags,
			     const struct spa_pod **, uint32_t);
static struct pw_buffer *(*dequeue_buffer)(struct pw_stream *);
static const char *(*stream_name)(struct pw_stream *);

/* Looked up by name: a program the app starts inherits the preload and may have no PipeWire. */
__attribute__((constructor)) static void find(void)
{
	const char *path = getenv("PULLS");

	connect_stream = dlsym(RTLD_NEXT, "pw_stream_connect");
	dequeue_buffer = dlsym(RTLD_NEXT, "pw_stream_dequeue_buffer");
	stream_name = dlsym(RTLD_NEXT, "pw_stream_get_name");
	if (path && dequeue_buffer)
		out = open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC, 0644);
}

int pw_stream_connect(struct pw_stream *stream, enum pw_direction direction, uint32_t target, enum pw_stream_flags flags,
		      const struct spa_pod **params, uint32_t n_params)
{
	pthread_mutex_lock(&opening);
	for (int i = 0; i < STREAMS; i++) {
		struct entry *entry = &entries[i];

		/* A new stream may have the address of one that is gone. */
		if (entry->stream && entry->stream != stream)
			continue;
		entry->buffers = entry->frames = 0;
		entry->lines = direction == PW_DIRECTION_OUTPUT ? 0 : MOST_LINES;
		snprintf(entry->name, sizeof(entry->name), "%s", stream_name(stream));
		__atomic_store_n(&entry->stream, stream, __ATOMIC_RELEASE);
		break;
	}
	pthread_mutex_unlock(&opening);
	return connect_stream(stream, direction, target, flags, params, n_params);
}

struct pw_buffer *pw_stream_dequeue_buffer(struct pw_stream *stream)
{
	struct pw_buffer *buffer = dequeue_buffer(stream);
	struct entry *entry = entries, *end = entries + STREAMS;

	while (entry < end && __atomic_load_n(&entry->stream, __ATOMIC_ACQUIRE) != stream)
		entry++;
	if (!buffer || entry == end || entry->lines >= MOST_LINES)
		return buffer;
	if (entry->buffers++ == 0 || buffer->requested != entry->frames) {
		char line[96];
		int size = snprintf(line, sizeof(line), "%s %" PRIu64 " %" PRIu64 "\n", entry->name, entry->buffers,
				    buffer->requested);

		entry->frames = buffer->requested;
		entry->lines++;
		if (write(out, line, size) != size)
			entry->lines = MOST_LINES;
	}
	return buffer;
}
