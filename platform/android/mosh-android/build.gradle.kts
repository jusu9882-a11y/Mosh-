plugins {
    id("com.android.library")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.jusu.mosh"
    compileSdk = 35
    ndkVersion = "27.2.12479018"

    defaultConfig {
        minSdk = 23
        ndk { abiFilters += listOf("arm64-v8a", "armeabi-v7a", "x86_64") }
        consumerProguardFiles("consumer-rules.pro")
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }

    sourceSets["main"].java.srcDir("../src/main/kotlin")
    sourceSets["main"].jniLibs.srcDir("../src/main/jniLibs")
}

dependencies {
    implementation("androidx.activity:activity-ktx:1.10.1")
    implementation("androidx.lifecycle:lifecycle-runtime-ktx:2.8.7")
    implementation("androidx.camera:camera-camera2:1.7.0")
    implementation("androidx.camera:camera-core:1.7.0")
    implementation("androidx.camera:camera-lifecycle:1.7.0")
    implementation("androidx.camera:camera-view:1.7.0")
}

val verifyMoshNativeLibraries by tasks.registering {
    doLast {
        val abis = listOf("arm64-v8a", "armeabi-v7a", "x86_64")
        val missing = abis.map { file("../src/main/jniLibs/$it/libmoshc.so") }.filterNot { it.isFile }
        check(missing.isEmpty()) {
            "Missing Mosh native libraries: ${missing.joinToString()}. Build them with cargo-ndk before assembling the Android library."
        }
    }
}

tasks.named("preBuild").configure {
    dependsOn(verifyMoshNativeLibraries)
}
