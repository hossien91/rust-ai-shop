pluginManagement {
    repositories {
        // Locally, Aliyun mirrors come first: dl.google.com GET is blocked
        // in this environment (404 on every artifact GET). On GitHub-hosted
        // runners (CI=true) the official repositories are reachable and the
        // mirrors occasionally answer with a 502, which Gradle treats as a
        // hard failure instead of falling through to the next repository.
        if (System.getenv("CI").isNullOrEmpty()) {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/central") }
            maven { url = uri("https://maven.aliyun.com/repository/gradle-plugin") }
        }
        google()
        mavenCentral()
        gradlePluginPortal()
    }
    resolutionStrategy {
        eachPlugin {
            if (requested.id.id == "com.android.application") {
                useModule("com.android.tools.build:gradle:" + requested.version.toString())
            }
        }
    }
}

dependencyResolutionManagement {
    repositoriesMode.set(RepositoriesMode.FAIL_ON_PROJECT_REPOS)
    repositories {
        if (System.getenv("CI").isNullOrEmpty()) {
            maven { url = uri("https://maven.aliyun.com/repository/google") }
            maven { url = uri("https://maven.aliyun.com/repository/central") }
        }
        google()
        mavenCentral()
    }
}

rootProject.name = "rust-ai-shop-android"
include(":app")
