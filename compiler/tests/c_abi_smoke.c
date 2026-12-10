#include "mosh.h"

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
    assert(strstr(result, "\"9.81\"") != NULL);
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
