#include <markdown_core_wire.h>

#include <jni.h>
#include <stdint.h>
#include <stdlib.h>

/* The MCB4 message's u32 length, which counts the whole message. */
static uint32_t message_length(const uint8_t *message) {
    return (uint32_t)message[4] | (uint32_t)message[5] << 8 | (uint32_t)message[6] << 16 | (uint32_t)message[7] << 24;
}

/* Every entry point below returns an MCB4 message (docs/architecture/
 * wire-format.md) this way. NULL with no exception pending means
 * ALLOCATION_FAILED: the engine could not allocate the message, or it is longer
 * than a JVM array can hold. NULL with an exception pending is the JVM's own
 * failure to allocate. The Kotlin decoder owns everything after the copy, and
 * the engine's message is released here. */
static jbyteArray message_array(JNIEnv *environment, uint8_t *message) {
    uint32_t length;
    jbyteArray result;

    if (message == NULL) {
        return NULL;
    }
    length = message_length(message);
    result = NULL;
    if (length <= INT32_MAX) {
        /* NULL leaves the JVM's OutOfMemoryError pending. */
        result = (*environment)->NewByteArray(environment, (jsize)length);
        if (result != NULL) {
            (*environment)->SetByteArrayRegion(environment, result, 0, (jsize)length, (const jbyte *)message);
        }
    }
    markdown_core_wire_free(message);
    return result;
}

/* Points `*bytes` at the elements of `array`, NULL for an empty array. Zero
 * when the JVM cannot provide them, which leaves its exception pending. */
static int pin_bytes(JNIEnv *environment, jbyteArray array, jbyte **bytes) {
    *bytes = NULL;
    if ((*environment)->GetArrayLength(environment, array) == 0) {
        return 1;
    }
    *bytes = (*environment)->GetByteArrayElements(environment, array, NULL);
    return *bytes != NULL;
}

/* Releases what pin_bytes provided, without copying anything back. */
static void unpin_bytes(JNIEnv *environment, jbyteArray array, jbyte *bytes) {
    if (bytes != NULL) {
        (*environment)->ReleaseByteArrayElements(environment, array, bytes, JNI_ABORT);
    }
}

static jbyteArray JNICALL native_parse(JNIEnv *environment, jobject receiver, jbyteArray source) {
    jbyte *source_bytes;
    uint8_t *message;
    (void)receiver;

    if (!pin_bytes(environment, source, &source_bytes)) {
        return NULL;
    }
    message = markdown_core_wire_parse((const uint8_t *)source_bytes,
                                       (size_t)(*environment)->GetArrayLength(environment, source));
    unpin_bytes(environment, source, source_bytes);
    return message_array(environment, message);
}

static jlong JNICALL native_open_session(JNIEnv *environment, jobject receiver, jbyteArray source, jint unit) {
    jbyte *source_bytes;
    markdown_core_session *session;
    (void)receiver;

    if (!pin_bytes(environment, source, &source_bytes)) {
        return 0;
    }
    session = markdown_core_session_open((const uint8_t *)source_bytes,
                                         (size_t)(*environment)->GetArrayLength(environment, source),
                                         (uint8_t)unit);
    unpin_bytes(environment, source, source_bytes);
    return (jlong)(uintptr_t)session;
}

static void JNICALL native_close_session(JNIEnv *environment, jobject receiver, jlong handle) {
    (void)environment;
    (void)receiver;
    markdown_core_session_close((markdown_core_session *)(uintptr_t)handle);
}

static jlong JNICALL native_session_revision(JNIEnv *environment, jobject receiver, jlong handle) {
    (void)environment;
    (void)receiver;
    return (jlong)markdown_core_session_revision((const markdown_core_session *)(uintptr_t)handle);
}

static jbyteArray JNICALL native_edit_session(
    JNIEnv *environment,
    jobject receiver,
    jlong handle,
    jlong base_revision,
    jbyteArray edits
) {
    jbyte *edit_bytes;
    uint8_t *message;
    (void)receiver;

    if (!pin_bytes(environment, edits, &edit_bytes)) {
        return NULL;
    }
    message = markdown_core_session_edit((markdown_core_session *)(uintptr_t)handle,
                                         (uint64_t)base_revision,
                                         (const uint8_t *)edit_bytes,
                                         (size_t)(*environment)->GetArrayLength(environment, edits));
    unpin_bytes(environment, edits, edit_bytes);
    return message_array(environment, message);
}

static jbyteArray JNICALL native_session_document(JNIEnv *environment, jobject receiver, jlong handle) {
    (void)receiver;
    return message_array(environment, markdown_core_session_document((const markdown_core_session *)(uintptr_t)handle));
}

static jbyteArray JNICALL native_session_text(JNIEnv *environment, jobject receiver, jlong handle) {
    (void)receiver;
    return message_array(environment, markdown_core_session_text((const markdown_core_session *)(uintptr_t)handle));
}

/* Points `*codes` at the elements of `array`, NULL for an empty array. Zero
 * when the JVM cannot provide them, which leaves its exception pending. */
static int pin_codes(JNIEnv *environment, jshortArray array, jshort **codes) {
    *codes = NULL;
    if ((*environment)->GetArrayLength(environment, array) == 0) {
        return 1;
    }
    *codes = (*environment)->GetShortArrayElements(environment, array, NULL);
    return *codes != NULL;
}

/* Releases what pin_codes provided, without copying anything back. */
static void unpin_codes(JNIEnv *environment, jshortArray array, jshort *codes) {
    if (codes != NULL) {
        (*environment)->ReleaseShortArrayElements(environment, array, codes, JNI_ABORT);
    }
}

/* Writes the session to `out_handle[0]` and returns NULL, or returns the
 * failure message of a refused profile. NULL with `out_handle[0]` left 0 is
 * ALLOCATION_FAILED, or the JVM's own failure with its exception pending. */
static jbyteArray JNICALL native_open_session_with_profile(
    JNIEnv *environment,
    jobject receiver,
    jbyteArray source,
    jint unit,
    jint base,
    jshortArray enable,
    jshortArray disable,
    jlongArray out_handle
) {
    jbyte *source_bytes;
    jshort *enable_codes;
    jshort *disable_codes;
    markdown_core_session *session;
    uint8_t *message;
    jlong handle;
    (void)receiver;

    if (!pin_bytes(environment, source, &source_bytes)) {
        return NULL;
    }
    if (!pin_codes(environment, enable, &enable_codes)) {
        unpin_bytes(environment, source, source_bytes);
        return NULL;
    }
    if (!pin_codes(environment, disable, &disable_codes)) {
        unpin_codes(environment, enable, enable_codes);
        unpin_bytes(environment, source, source_bytes);
        return NULL;
    }
    session = NULL;
    message = markdown_core_session_open_with_profile((const uint8_t *)source_bytes,
                                                      (size_t)(*environment)->GetArrayLength(environment, source),
                                                      (uint8_t)unit,
                                                      (uint8_t)base,
                                                      (const uint16_t *)enable_codes,
                                                      (size_t)(*environment)->GetArrayLength(environment, enable),
                                                      (const uint16_t *)disable_codes,
                                                      (size_t)(*environment)->GetArrayLength(environment, disable),
                                                      &session);
    unpin_codes(environment, disable, disable_codes);
    unpin_codes(environment, enable, enable_codes);
    unpin_bytes(environment, source, source_bytes);
    handle = (jlong)(uintptr_t)session;
    (*environment)->SetLongArrayRegion(environment, out_handle, 0, 1, &handle);
    return message_array(environment, message);
}

static jbyteArray JNICALL native_set_profile(
    JNIEnv *environment,
    jobject receiver,
    jlong handle,
    jlong base_revision,
    jint base,
    jshortArray enable,
    jshortArray disable
) {
    jshort *enable_codes;
    jshort *disable_codes;
    uint8_t *message;
    (void)receiver;

    if (!pin_codes(environment, enable, &enable_codes)) {
        return NULL;
    }
    if (!pin_codes(environment, disable, &disable_codes)) {
        unpin_codes(environment, enable, enable_codes);
        return NULL;
    }
    message = markdown_core_session_set_profile((markdown_core_session *)(uintptr_t)handle,
                                                (uint64_t)base_revision,
                                                (uint8_t)base,
                                                (const uint16_t *)enable_codes,
                                                (size_t)(*environment)->GetArrayLength(environment, enable),
                                                (const uint16_t *)disable_codes,
                                                (size_t)(*environment)->GetArrayLength(environment, disable));
    unpin_codes(environment, disable, disable_codes);
    unpin_codes(environment, enable, enable_codes);
    return message_array(environment, message);
}

static jlong JNICALL native_hold_session(JNIEnv *environment, jobject receiver, jlong handle) {
    (void)environment;
    (void)receiver;
    return (jlong)(uintptr_t)markdown_core_session_snapshot((const markdown_core_session *)(uintptr_t)handle);
}

static void JNICALL native_release_held(JNIEnv *environment, jobject receiver, jlong held) {
    (void)environment;
    (void)receiver;
    markdown_core_snapshot_close((markdown_core_snapshot *)(uintptr_t)held);
}

/* One number of a held revision; `what` is a HELD_* number of
 * PlatformParser.kt. An index is returned as its u32 and a pair as its u64. */
static jlong JNICALL native_held_number(
    JNIEnv *environment,
    jobject receiver,
    jlong held,
    jint what,
    jlong first,
    jlong second
) {
    const markdown_core_snapshot *snapshot = (const markdown_core_snapshot *)(uintptr_t)held;
    (void)environment;
    (void)receiver;

    switch (what) {
    case 0:
        return (jlong)markdown_core_snapshot_revision(snapshot);
    case 1:
        return (jlong)markdown_core_snapshot_tile_count(snapshot);
    case 2:
        return (jlong)markdown_core_snapshot_tile_at(snapshot, (uint32_t)first);
    case 3:
        return (jlong)markdown_core_snapshot_tile_of(snapshot, (uint64_t)first);
    case 4:
        return (jlong)markdown_core_snapshot_partner_of(snapshot, (uint32_t)first, (uint32_t)second);
    case 5:
        return (jlong)markdown_core_snapshot_container_bounds(snapshot, (uint32_t)first, (uint16_t)second);
    case 6:
        return (jlong)markdown_core_snapshot_unit_at(snapshot, (uint32_t)first);
    default:
        return (jlong)markdown_core_snapshot_cell_column_at(snapshot, (uint32_t)first, (uint32_t)second);
    }
}

/* One message of a held revision; `what` is a HELD_* message of
 * PlatformParser.kt. */
static jbyteArray JNICALL native_held_payload(
    JNIEnv *environment,
    jobject receiver,
    jlong held,
    jint what,
    jint tile,
    jlong start,
    jlong end
) {
    const markdown_core_snapshot *snapshot = (const markdown_core_snapshot *)(uintptr_t)held;
    uint8_t *message;
    (void)receiver;

    switch (what) {
    case 0:
        message = markdown_core_snapshot_document(snapshot);
        break;
    case 1:
        message = markdown_core_snapshot_text(snapshot);
        break;
    case 2:
        message = markdown_core_snapshot_tile_tokens(snapshot, (uint32_t)tile);
        break;
    case 3:
        message = markdown_core_snapshot_tile_nodes(snapshot, (uint32_t)tile);
        break;
    case 4:
        message = markdown_core_snapshot_tile_tokens_in(snapshot, (uint32_t)tile, (uint32_t)start, (uint32_t)end);
        break;
    case 5:
        message = markdown_core_snapshot_tile_nodes_in(snapshot, (uint32_t)tile, (uint32_t)start, (uint32_t)end);
        break;
    case 6:
        message = markdown_core_snapshot_table_columns(snapshot, (uint32_t)tile);
        break;
    default:
        message = markdown_core_snapshot_part_table_columns(snapshot, (uint32_t)tile, (uint32_t)start, (uint32_t)end);
        break;
    }
    return message_array(environment, message);
}

JNIEXPORT jint JNICALL JNI_OnLoad(JavaVM *virtual_machine, void *reserved) {
    static const JNINativeMethod methods[] = {
        {"parsePayload", "([B)[B", (void *)native_parse},
        {"openSession", "([BI)J", (void *)native_open_session},
        {"closeSession", "(J)V", (void *)native_close_session},
        {"sessionRevision", "(J)J", (void *)native_session_revision},
        {"editSessionPayload", "(JJ[B)[B", (void *)native_edit_session},
        {"sessionDocumentPayload", "(J)[B", (void *)native_session_document},
        {"sessionTextPayload", "(J)[B", (void *)native_session_text},
        {"openSessionWithProfile", "([BII[S[S[J)[B", (void *)native_open_session_with_profile},
        {"setProfilePayload", "(JJI[S[S)[B", (void *)native_set_profile},
        {"holdSession", "(J)J", (void *)native_hold_session},
        {"releaseHeld", "(J)V", (void *)native_release_held},
        {"heldNumber", "(JIJJ)J", (void *)native_held_number},
        {"heldPayload", "(JIIJJ)[B", (void *)native_held_payload},
    };
    JNIEnv *environment;
    jclass parser_class;
    (void)reserved;

    (*virtual_machine)->GetEnv(virtual_machine, (void **)&environment, JNI_VERSION_1_6);
    parser_class = (*environment)->FindClass(environment, "com/nouprax/markdown/core/JniParser");
    (*environment)->RegisterNatives(environment, parser_class, methods, (jint)(sizeof(methods) / sizeof(methods[0])));
    return JNI_VERSION_1_6;
}
