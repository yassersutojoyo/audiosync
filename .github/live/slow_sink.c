// An output that reports `ns` of delay and keeps all it is given: a PipeWire
// sink whose samples go to a raw float file, with the clock of each buffer; or
// the listener behind such a sink, which reports the delay to it.
#include <pipewire/pipewire.h>
#include <signal.h>
#include <spa/param/audio/format-utils.h>
#include <spa/param/latency-utils.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

struct data {
    struct pw_main_loop *loop;
    struct pw_stream *stream;
    uint64_t ns;
    uint64_t frames;
    FILE *raw;
    FILE *times;
};

static uint64_t now(void)
{
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return (uint64_t)ts.tv_sec * 1000000000ull + (uint64_t)ts.tv_nsec;
}

static void report(struct data *d)
{
    uint8_t buffer[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buffer, sizeof(buffer));
    struct spa_latency_info info;
    const struct spa_pod *params[1];

    memset(&info, 0, sizeof(info));
    info.direction = SPA_DIRECTION_INPUT;
    info.min_ns = d->ns;
    info.max_ns = d->ns;
    params[0] = spa_latency_build(&b, SPA_PARAM_Latency, &info);
    pw_stream_update_params(d->stream, params, 1);
}

static void on_param(void *userdata, uint32_t id, const struct spa_pod *param)
{
    if (param != NULL && id == SPA_PARAM_Format)
        report(userdata);
}

static void on_state(void *userdata, enum pw_stream_state old, enum pw_stream_state state,
                     const char *error)
{
    (void)userdata;
    fprintf(stderr, "sink: %s to %s %s\n", pw_stream_state_as_string(old),
            pw_stream_state_as_string(state), error ? error : "");
}

static void on_process(void *userdata)
{
    struct data *d = userdata;
    struct pw_buffer *b;

    while ((b = pw_stream_dequeue_buffer(d->stream)) != NULL) {
        struct spa_data *s = &b->buffer->datas[0];
        if (s->data != NULL && s->maxsize > 0) {
            uint32_t offset = SPA_MIN(s->chunk->offset, s->maxsize);
            uint32_t size = SPA_MIN(s->chunk->size, s->maxsize - offset);
            uint32_t frames = size / 8;
            fprintf(d->times, "%llu %llu\n", (unsigned long long)now(),
                    (unsigned long long)d->frames);
            fwrite(SPA_PTROFF(s->data, offset, void), 8, frames, d->raw);
            d->frames += frames;
            fflush(d->raw);
            fflush(d->times);
        }
        pw_stream_queue_buffer(d->stream, b);
    }
}

static const struct pw_stream_events events = {
    PW_VERSION_STREAM_EVENTS,
    .state_changed = on_state,
    .param_changed = on_param,
    .process = on_process,
};

static void on_quit(void *userdata, int number)
{
    (void)number;
    pw_main_loop_quit(((struct data *)userdata)->loop);
}

int main(int argc, char **argv)
{
    struct data d = { 0 };
    uint8_t buffer[1024];
    struct spa_pod_builder b = SPA_POD_BUILDER_INIT(buffer, sizeof(buffer));
    const struct spa_pod *params[1];
    struct pw_properties *props;
    enum pw_stream_flags flags = PW_STREAM_FLAG_MAP_BUFFERS;
    char path[4096];

    if (argc != 6) {
        fprintf(stderr, "usage: slow_sink NAME NS FILE BLUETOOTH stream|auto|SOURCE\n");
        return 2;
    }
    d.ns = strtoull(argv[2], NULL, 10);
    d.raw = fopen(argv[3], "wb");
    snprintf(path, sizeof(path), "%s.times", argv[3]);
    d.times = fopen(path, "w");
    if (d.raw == NULL || d.times == NULL)
        return 1;
    pw_init(&argc, &argv);
    d.loop = pw_main_loop_new(NULL);
    pw_loop_add_signal(pw_main_loop_get_loop(d.loop), SIGTERM, on_quit, &d);
    pw_loop_add_signal(pw_main_loop_get_loop(d.loop), SIGINT, on_quit, &d);
    props = pw_properties_new(PW_KEY_MEDIA_CLASS, "Audio/Sink", PW_KEY_NODE_NAME, argv[1],
                              PW_KEY_NODE_DESCRIPTION, "Slow speaker", "audio.position", "[ FL FR ]",
                              "node.always-process", "true", "node.pause-on-idle", "false",
                              "session.suspend-timeout-seconds", "0", "priority.session", "2000", NULL);
    if (strcmp(argv[4], "1") == 0)
        pw_properties_set(props, "device.api", "bluez5");
    if (strcmp(argv[5], "stream") != 0)
        flags |= PW_STREAM_FLAG_AUTOCONNECT;
    if (strcmp(argv[5], "stream") != 0 && strcmp(argv[5], "auto") != 0) {
        pw_properties_set(props, PW_KEY_MEDIA_CLASS, "Stream/Input/Audio");
        pw_properties_set(props, "target.object", argv[5]);
        pw_properties_set(props, "stream.capture.sink", "true");
    }
    d.stream = pw_stream_new_simple(pw_main_loop_get_loop(d.loop), "slow sink", props, &events, &d);
    params[0] = spa_format_audio_raw_build(
        &b, SPA_PARAM_EnumFormat,
        &SPA_AUDIO_INFO_RAW_INIT(.format = SPA_AUDIO_FORMAT_F32, .rate = 48000, .channels = 2,
                                 .position = { SPA_AUDIO_CHANNEL_FL, SPA_AUDIO_CHANNEL_FR }));
    if (pw_stream_connect(d.stream, PW_DIRECTION_INPUT, PW_ID_ANY, flags, params, 1) < 0)
        return 1;
    pw_main_loop_run(d.loop);
    pw_stream_destroy(d.stream);
    pw_main_loop_destroy(d.loop);
    fclose(d.raw);
    fclose(d.times);
    return 0;
}
