plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

android {
    namespace = "com.jusu.mosh.demo"
    compileSdk = 36

    defaultConfig {
        applicationId = "com.jusu.mosh.sensor-demo"
        minSdk = 23
        targetSdk = 35
        versionCode = 1
        versionName = "0.1.0"
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }

    kotlinOptions {
        jvmTarget = "17"
    }
}

dependencies {
    implementation(project(":mosh-android"))
    implementation("androidx.activity:activity-ktx:1.10.1")
}
