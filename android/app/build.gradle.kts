plugins {
    id("com.android.application")
    id("org.jetbrains.kotlin.android")
}

// scripts/build-apk.sh passes the locally generated keystore with -Pvt.keystore=... etc.
val vtKeystore = providers.gradleProperty("vt.keystore").orNull

android {
    namespace = "dev.virtualthere.server"
    compileSdk = 34
    ndkVersion = "27.2.12479018"

    defaultConfig {
        applicationId = "dev.virtualthere.server"
        minSdk = 24
        targetSdk = 34
        versionCode = 1
        versionName = "0.1.0"
    }

    signingConfigs {
        if (vtKeystore != null) {
            create("release") {
                storeFile = file(vtKeystore)
                storePassword = providers.gradleProperty("vt.storepass").get()
                keyAlias = providers.gradleProperty("vt.keyalias").get()
                keyPassword = providers.gradleProperty("vt.keypass").get()
            }
        }
    }

    buildTypes {
        release {
            isMinifyEnabled = false
            signingConfig = if (vtKeystore != null) signingConfigs.getByName("release") else null
        }
    }

    compileOptions {
        sourceCompatibility = JavaVersion.VERSION_17
        targetCompatibility = JavaVersion.VERSION_17
    }
    kotlinOptions {
        jvmTarget = "17"
    }

    lint {
        // Release builds must not depend on lint downloading anything or failing on style.
        checkReleaseBuilds = false
        abortOnError = false
    }

    packaging {
        jniLibs {
            // Keep the .so files uncompressed and page aligned inside the APK.
            useLegacyPackaging = false
        }
    }
}
