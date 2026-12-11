#include "mosh.h"
#include "mosh_string.h"

#include <assert.h>
#include <math.h>
#include <stdio.h>
#include <string.h>

int main(void) {
    MoshRuntime *runtime = mosh_runtime_new();
    assert(runtime != NULL);

    char *version = mosh_runtime_version();
    assert(version != NULL);
    assert(version[0] != '\0');
    mosh_string_free(version);

    const uint8_t utf8[] = { 'M', 'o', 's', 'h', ' ', 0xF0, 0x9F, 0xA6, 0x80 };
    MoshString original;
    MoshString cloned;
    assert(mosh_string_new(utf8, sizeof(utf8), &original) == 0);
    assert(mosh_string_len(&original) == sizeof(utf8));
    assert(memcmp(mosh_string_data(&original), utf8, sizeof(utf8)) == 0);
    assert(mosh_string_clone(&original, &cloned) == 0);
    assert(mosh_string_len(&cloned) == sizeof(utf8));
    assert(memcmp(mosh_string_data(&cloned), utf8, sizeof(utf8)) == 0);

    const uint8_t suffix[] = {' ', 0xF0, 0x9F, 0xA6, 0x80};
    MoshString suffix_string;
    MoshString joined;
    assert(mosh_string_new(suffix, sizeof(suffix), &suffix_string) == 0);
    assert(mosh_string_concat(&original, &suffix_string, &joined) == 0);
    assert(mosh_string_concat(&original, &suffix_string, &original) == 1);
    const uint8_t expected_joined[] = {
        'M', 'o', 's', 'h', ' ', 0xF0, 0x9F, 0xA6, 0x80,
        ' ', 0xF0, 0x9F, 0xA6, 0x80
    };
    assert(mosh_string_len(&joined) == sizeof(expected_joined));
    assert(memcmp(mosh_string_data(&joined), expected_joined, sizeof(expected_joined)) == 0);
    assert(mosh_string_equal(&original, &cloned) == 1);
    assert(mosh_string_equal(&original, &suffix_string) == 0);
    assert(mosh_string_equal(NULL, &suffix_string) == 0);
    mosh_string_drop(&joined);
    mosh_string_drop(&suffix_string);
    mosh_string_drop(&original);
    mosh_string_drop(&cloned);

    const uint8_t invalid_utf8[] = { 0xFF };
    MoshString invalid_output;
    assert(mosh_string_new(invalid_utf8, sizeof(invalid_utf8), &invalid_output) == 2);
    MoshString empty;
    assert(mosh_string_new(NULL, 0, &empty) == 0);
    assert(mosh_string_len(&empty) == 0);
    mosh_string_drop(&empty);

    const char source[] = "let answer = 40 + 2\nanswer\n";
    char *result = mosh_runtime_eval(runtime, source);
    assert(result != NULL);
    assert(strstr(result, "\"ok\":true") != NULL);
    assert(strstr(result, "\"value\":\"42\"") != NULL);
    mosh_string_free(result);

    result = mosh_runtime_eval(runtime, NULL);
    assert(result != NULL);
    assert(strstr(result, "source pointer is null") != NULL);
    mosh_string_free(result);

    assert(!mosh_runtime_submit_camera_frame(
        runtime, 1, 1, 0, 0, 1, 1, NULL, 1
    ));

    const float reading[] = {0.25f, -1.5f, 9.81f};
    assert(mosh_runtime_submit_sensor_event(
        runtime, 1, 1234, 3, reading, sizeof(reading) / sizeof(reading[0])
    ));
    result = mosh_runtime_eval(runtime, "device.sensors.latest()");
    assert(result != NULL);
    assert(strstr(result, "\"ok\":true") != NULL);
    assert(strstr(result, "9.81") != NULL);
    mosh_string_free(result);

    const float invalid_reading[] = {NAN};
    assert(!mosh_runtime_submit_sensor_event(
        runtime, 1, 1235, 3, invalid_reading,
        sizeof(invalid_reading) / sizeof(invalid_reading[0])
    ));
    assert(!mosh_runtime_submit_sensor_event(runtime, 0, 1236, 3, reading, 3));
    assert(!mosh_runtime_submit_sensor_event(runtime, 1, 1237, 3, reading, 0));
    assert(!mosh_runtime_submit_sensor_event(runtime, 1, 1238, 3, NULL, 3));

    mosh_runtime_free(runtime);
    mosh_runtime_free(NULL);
    puts("Mosh C ABI smoke test passed");
    return 0;
}
