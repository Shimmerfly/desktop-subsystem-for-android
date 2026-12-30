package io.github.thisisthepy.dsa.agent.tasks

import io.github.thisisthepy.dsa.agent.AGENT
import io.github.thisisthepy.dsa.agent.decode
import io.github.thisisthepy.dsa.control.v1.Envelope
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class InstalledAppReporterTest {
    private val sent = mutableListOf<Envelope>()
    private var channelUp = true
    private val reporter = InstalledAppReporter(AGENT) { frame ->
        if (channelUp) sent += decode(frame)
        channelUp
    }

    private fun update(apps: List<LauncherApp>, force: Boolean = false) =
        read(AppList(apps, emptyList(), complete = true), force)

    private fun icons(list: AppList) = list.missingIcons(reporter.icons(), AGENT)

    private fun read(list: AppList, force: Boolean = false) = reporter.update(list, icons(list), force)

    private fun app(packageName: String, label: String = "Name of $packageName", icon: Byte = 1) =
        LauncherApp(packageName, label, byteArrayOf(icon, 2, 3))

    private fun described() = sent.filter { it.hasInstalledApp() }.map { it.installedApp.packageName }

    private fun lists() = sent.filter { it.hasInstalledApps() }.map { it.installedApps.packageNamesList }

    @Test
    fun fr7_every_app_is_described_then_listed_in_package_order() {
        update(listOf(app("org.example.maps"), app("org.example.clock"), app(AGENT)))

        assertEquals(
            listOf(Envelope.BodyCase.INSTALLED_APP, Envelope.BodyCase.INSTALLED_APP, Envelope.BodyCase.INSTALLED_APPS),
            sent.map { it.bodyCase },
        )
        assertEquals(listOf("org.example.clock", "org.example.maps"), described())
        assertEquals(listOf(listOf("org.example.clock", "org.example.maps")), lists())
        val clock = sent[0].installedApp
        assertEquals("Name of org.example.clock", clock.label)
        assertArrayEquals(byteArrayOf(1, 2, 3), clock.iconPng.toByteArray())
    }

    @Test
    fun fr7_nothing_is_sent_while_nothing_changes() {
        update(listOf(app("org.example.clock")))
        sent.clear()

        update(listOf(app("org.example.clock")))

        assertTrue(sent.isEmpty())
    }

    @Test
    fun fr7_an_installed_app_is_described_and_the_list_sent_again() {
        update(listOf(app("org.example.clock")))
        sent.clear()

        update(listOf(app("org.example.clock"), app("org.example.maps")))

        assertEquals(listOf("org.example.maps"), described())
        assertEquals(listOf(listOf("org.example.clock", "org.example.maps")), lists())
    }

    @Test
    fun fr7_a_removed_app_leaves_the_list() {
        update(listOf(app("org.example.clock"), app("org.example.maps")))
        sent.clear()

        update(listOf(app("org.example.clock")))

        assertEquals(emptyList<String>(), described())
        assertEquals(listOf(listOf("org.example.clock")), lists())
    }

    @Test
    fun fr7_an_updated_app_with_a_new_name_or_icon_is_described_again() {
        update(listOf(app("org.example.clock")))
        sent.clear()

        update(listOf(app("org.example.clock", icon = 9)))

        assertEquals(listOf("org.example.clock"), described())
        assertEquals(listOf(listOf("org.example.clock")), lists())
    }

    @Test
    fun fr7_a_new_connection_describes_every_app_again() {
        update(listOf(app("org.example.clock")))
        sent.clear()

        reporter.resend()
        update(listOf(app("org.example.clock")))

        assertEquals(listOf("org.example.clock"), described())
        assertEquals(listOf(listOf("org.example.clock")), lists())
    }

    @Test
    fun fr7_what_could_not_be_sent_is_sent_on_the_next_update() {
        channelUp = false
        update(listOf(app("org.example.clock")))
        channelUp = true

        update(listOf(app("org.example.clock")))

        assertEquals(listOf("org.example.clock"), described())
        assertEquals(listOf(listOf("org.example.clock")), lists())
    }

    private fun detailed(versionCode: Long = 3, dataBytes: Long = 4096) = LauncherApp(
        "org.example.notes", "Notes", byteArrayOf(1),
        versionName = "1.$versionCode", versionCode = versionCode,
        firstInstallTimeMs = 1_700_000_000_000, lastUpdateTimeMs = 1_710_000_000_000,
        systemApp = false, appBytes = 1_000_000, dataBytes = dataBytes, cacheBytes = 512,
    )

    @Test
    fun fr23_each_app_carries_its_version_dates_sizes_and_kind() {
        update(listOf(detailed(), app("org.example.clock")))

        val notes = sent.first { it.hasInstalledApp() && it.installedApp.packageName == "org.example.notes" }.installedApp
        assertEquals("1.3", notes.versionName)
        assertEquals(3L, notes.versionCode)
        assertEquals(1_700_000_000_000, notes.firstInstallTimeMs)
        assertEquals(1_710_000_000_000, notes.lastUpdateTimeMs)
        assertEquals(false, notes.systemApp)
        assertEquals(1_000_000L, notes.appBytes)
        assertEquals(4096L, notes.dataBytes)
        assertEquals(512L, notes.cacheBytes)
    }

    @Test
    fun fr35_apps_sharing_a_user_id_are_approved_as_one_group() {
        val one = LauncherApp("org.example.one", "One", byteArrayOf(1), sharedUserId = "org.example.shared")
        val two = LauncherApp("org.example.two", "Two", byteArrayOf(2), sharedUserId = "org.example.shared")
        update(listOf(one, two, app("org.example.alone")))

        val byPackage = sent.filter { it.hasInstalledApp() }.associate { it.installedApp.packageName to it.installedApp }
        assertEquals("org.example.shared", byPackage.getValue("org.example.one").sharedUserId)
        assertEquals("org.example.shared", byPackage.getValue("org.example.two").sharedUserId)
        assertEquals("", byPackage.getValue("org.example.alone").sharedUserId)

        // An app that joins a group is described again, so the host groups it at once.
        sent.clear()
        update(listOf(one, two, LauncherApp("org.example.alone", "Name of org.example.alone", byteArrayOf(1, 2, 3), sharedUserId = "org.example.shared")))
        assertEquals(listOf("org.example.alone"), described())
    }

    @Test
    fun fr44_the_host_hears_which_apps_are_games() {
        val game = LauncherApp("com.ustwo.monumentvalley", "Monument Valley", byteArrayOf(1), game = true)
        update(listOf(game, app("org.example.notes")))

        val byPackage = sent.filter { it.hasInstalledApp() }.associate { it.installedApp.packageName to it.installedApp }
        assertEquals(true, byPackage.getValue("com.ustwo.monumentvalley").game)
        assertEquals(false, byPackage.getValue("org.example.notes").game)

        // An app whose category changes in an update is described again.
        sent.clear()
        update(listOf(game, LauncherApp("org.example.notes", "Name of org.example.notes", byteArrayOf(1, 2, 3), game = true)))
        assertEquals(listOf("org.example.notes"), described())
    }

    @Test
    fun fr23_a_new_version_or_size_describes_the_app_again() {
        update(listOf(detailed()))
        sent.clear()

        update(listOf(detailed(versionCode = 4)))
        update(listOf(detailed(versionCode = 4, dataBytes = 8192)))

        assertEquals(listOf("org.example.notes", "org.example.notes"), described())
        assertEquals(2, lists().size)
    }

    @Test
    fun fr23_a_forced_update_sends_the_list_even_when_nothing_changed() {
        update(listOf(detailed()))
        sent.clear()

        update(listOf(detailed()), force = true)

        assertEquals(emptyList<String>(), described())
        assertEquals(listOf(listOf("org.example.notes")), lists())
    }

    @Test
    fun fr28_the_host_hears_which_user_each_app_runs_as() {
        fun notes(uid: Int) = LauncherApp("org.example.notes", "Notes", byteArrayOf(1), uid = uid)
        update(listOf(notes(10_123)))
        assertEquals(10_123, sent.first { it.hasInstalledApp() }.installedApp.uid)

        // Uninstalled and installed again between two lists: the same app under another user.
        sent.clear()
        update(listOf(notes(10_124)))
        assertEquals(10_124, sent.first { it.hasInstalledApp() }.installedApp.uid)
    }

    @Test
    fun fr28_apps_no_launcher_lists_are_named_and_the_list_says_whether_it_is_complete() {
        val keyboard = UnlistedApp("org.example.keyboard", "Keyboard", 10_200)
        val listed = UnlistedApp("org.example.clock", "Clock", 10_201)
        val clock = listOf(app("org.example.clock"))
        read(AppList(clock, emptyList(), complete = false))
        val locked = sent.last().installedApps
        assertEquals(false, locked.complete)
        assertEquals(0, locked.unlistedAppsCount)

        // The storage is unlocked: the list goes again though no listed app changed.
        sent.clear()
        read(AppList(clock, listOf(keyboard, listed, UnlistedApp(AGENT, "Agent", 10_202)), complete = true))
        val unlocked = sent.last().installedApps
        assertEquals(true, unlocked.complete)
        val only = unlocked.unlistedAppsList.single()
        assertEquals("org.example.keyboard", only.packageName)
        assertEquals("Keyboard", only.label)
        assertEquals(10_200, only.uid)

        sent.clear()
        read(AppList(clock, listOf(keyboard), complete = true))
        assertTrue(sent.isEmpty())
        read(AppList(clock, emptyList(), complete = true))
        assertEquals(0, sent.single().installedApps.unlistedAppsCount)
    }

    @Test
    fun fr37_the_icon_of_an_app_no_launcher_lists_goes_once_before_the_list() {
        val drawn = mutableListOf<String>()
        fun update(vararg apps: UnlistedApp) {
            val list = AppList(emptyList(), apps.toList(), complete = true) {
                drawn += it
                byteArrayOf(7)
            }
            read(list)
        }
        val keyboard = UnlistedApp("org.example.keyboard", "Keyboard", 10_200, lastUpdateTimeMs = 5)
        update(keyboard, UnlistedApp(AGENT, "Agent", 10_202))
        assertEquals(listOf(Envelope.BodyCase.UNLISTED_APP_ICON, Envelope.BodyCase.INSTALLED_APPS), sent.map { it.bodyCase })
        val icon = sent.first().unlistedAppIcon
        assertEquals("org.example.keyboard", icon.packageName)
        assertArrayEquals(byteArrayOf(7), icon.iconPng.toByteArray())
        assertEquals(5L, icon.lastUpdateTimeMs)

        // Neither drawn nor sent again until the app is updated, or the host is another.
        sent.clear()
        update(keyboard)
        assertTrue(sent.isEmpty())
        update(keyboard.copy(lastUpdateTimeMs = 6))
        assertEquals(listOf(Envelope.BodyCase.UNLISTED_APP_ICON, Envelope.BodyCase.INSTALLED_APPS), sent.map { it.bodyCase })
        reporter.resend()
        update(keyboard.copy(lastUpdateTimeMs = 6))
        assertEquals(List(3) { "org.example.keyboard" }, drawn)
    }

    @Test
    fun fr37_an_icon_that_could_not_be_sent_holds_the_list_back() {
        channelUp = false
        val list = AppList(emptyList(), listOf(UnlistedApp("org.example.keyboard", "Keyboard", 10_200)), complete = true)
        read(list)
        channelUp = true
        read(list)
        assertEquals(listOf(Envelope.BodyCase.UNLISTED_APP_ICON, Envelope.BodyCase.INSTALLED_APPS), sent.map { it.bodyCase })
    }

    @Test
    fun fr37_a_host_that_connected_since_the_list_was_read_gets_it_with_every_icon() {
        val list = AppList(emptyList(), listOf(UnlistedApp("org.example.keyboard", "Keyboard", 10_200)), complete = true)
        read(list)
        // The next list is read while the host has the icon, and the host then connects again.
        val none = icons(list)
        assertTrue(none.isEmpty())
        reporter.resend()
        sent.clear()
        reporter.update(list, none)
        assertTrue(sent.isEmpty())
        read(list)
        assertEquals(listOf(Envelope.BodyCase.UNLISTED_APP_ICON, Envelope.BodyCase.INSTALLED_APPS), sent.map { it.bodyCase })
    }

    @Test
    fun nfr4_an_app_that_turns_its_receivers_on_and_off_has_no_list_read() {
        val activities = setOf("org.example.mail.Compose")
        val changes = { components: List<String>? -> changesAppList("org.example.mail", components) { it in activities } }

        assertFalse(changes(listOf("androidx.work.impl.background.systemalarm.RescheduleReceiver")))
        assertTrue(changes(listOf("org.example.mail.SyncService", "org.example.mail.Compose")))
        // The app itself goes by its package's name.
        assertTrue(changes(listOf("org.example.mail")))
        // A broadcast that does not say what changed.
        assertTrue(changes(null))
        assertTrue(changes(emptyList()))
        assertTrue(changesAppList(null, listOf("org.example.mail.SyncService")) { false })
    }
}
