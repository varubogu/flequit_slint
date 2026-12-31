# Android build

Produces `com.varubogu.flequit` from the same Rust sources as the desktop app.
Gradle is only here to compile the few Java classes and package the APK; the rest
of the application code is the `flequit-app` cdylib.

## Prerequisites

- Android SDK (platform 35, build-tools) and NDK r26+
- `ANDROID_HOME` and `ANDROID_NDK_HOME` set
- `rustup target add aarch64-linux-android x86_64-linux-android`
- `cargo install cargo-ndk`

## Build

```sh
cd mobile/android
./gradlew assembleDebug        # or assembleRelease
```

`preBuild` runs `cargo-ndk`, which writes `libflequit_app.so` into
`app/src/main/jniLibs/<abi>/` for every ABI listed in `app/build.gradle.kts`.

## Test

```sh
./gradlew testDebugUnitTest    # the Java code, on a simulated Android
```

## Run

```sh
./gradlew installDebug
adb shell am start -n com.varubogu.flequit/.FlequitActivity
adb logcat -s flequit          # the tag the platform log sink writes under
```

## What lives where

| Concern | Location |
| --- | --- |
| Entry point (`android_main`) | `crates/client/flequit-app/src/entry_android.rs` |
| Paths, notifications, intents | `crates/client/flequit-platform/src/platform/android.rs` |
| SAF picker, login page and lifecycle glue | `app/src/main/java/com/varubogu/flequit/FlequitActivity.java` |
| Files in a picked sync folder | `SyncFolders.java`, next to it |
| Scheduled reminders | `Reminders.java` and `ReminderReceiver.java`, next to it |

`FlequitActivity` exists because the Storage Access Framework, a login page in
the browser and the activity lifecycle report their results to the `Activity`
rather than to the caller. It forwards them across JNI to the `Java_com_varubogu_flequit_FlequitActivity_*`
functions in `android.rs`.

Scheduled reminders are Java because Android starts a fresh process for them,
without the activity or the Rust library. To see the registered alarm:
`adb shell dumpsys alarm | grep flequit`.

## Known gaps

- The launcher icon is a framework placeholder.
- Nothing in this directory has been run on a device yet; see `plans/plan.md`.
