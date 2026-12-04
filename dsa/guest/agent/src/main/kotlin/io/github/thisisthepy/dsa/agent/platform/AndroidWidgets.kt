package io.github.thisisthepy.dsa.agent.platform

import android.app.ActivityOptions
import android.app.PendingIntent
import android.app.Presentation
import android.appwidget.AppWidgetHost
import android.appwidget.AppWidgetHostView
import android.appwidget.AppWidgetManager
import android.appwidget.AppWidgetProviderInfo
import android.content.BroadcastReceiver
import android.content.ComponentName
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.HardwareRenderer
import android.graphics.Matrix
import android.graphics.Outline
import android.graphics.Path
import android.graphics.PixelFormat
import android.graphics.PorterDuff
import android.graphics.Rect
import android.graphics.RenderNode
import android.graphics.drawable.AdaptiveIconDrawable
import android.graphics.drawable.AnimatedImageDrawable
import android.graphics.drawable.AnimatedVectorDrawable
import android.graphics.drawable.BitmapDrawable
import android.graphics.drawable.ColorDrawable
import android.graphics.drawable.Drawable
import android.graphics.drawable.DrawableContainer
import android.graphics.drawable.DrawableWrapper
import android.graphics.drawable.LayerDrawable
import android.graphics.drawable.RippleDrawable
import android.hardware.HardwareBuffer
import android.hardware.display.DisplayManager
import android.hardware.display.VirtualDisplay
import android.media.ImageReader
import android.os.Bundle
import android.os.Handler
import android.os.HandlerThread
import android.os.Looper
import android.os.SystemClock
import android.os.UserManager
import android.util.SizeF
import android.view.Display
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.ViewParent
import android.view.WindowManager
import android.view.accessibility.AccessibilityNodeInfo
import android.widget.AbsListView
import android.widget.AdapterView
import android.widget.AdapterViewAnimator
import android.widget.AnalogClock
import android.widget.CompoundButton
import android.widget.FrameLayout
import android.widget.ImageView
import android.widget.ListView
import android.widget.ProgressBar
import android.widget.RemoteViews
import android.widget.Switch
import android.widget.TextClock
import android.widget.TextView
import android.widget.ViewAnimator
import io.github.thisisthepy.dsa.agent.Log
import io.github.thisisthepy.dsa.agent.Scheduler
import io.github.thisisthepy.dsa.agent.accessibility.AccessibilityExport
import io.github.thisisthepy.dsa.agent.accessibility.NodeHandle
import io.github.thisisthepy.dsa.agent.accessibility.NodeInfo
import io.github.thisisthepy.dsa.agent.accessibility.RangeInfo
import io.github.thisisthepy.dsa.agent.accessibility.WidgetNodes
import io.github.thisisthepy.dsa.agent.memory.IdleRelease
import io.github.thisisthepy.dsa.agent.tasks.TaskBounds
import io.github.thisisthepy.dsa.agent.widgets.FrameGate
import io.github.thisisthepy.dsa.agent.widgets.GpuNeed
import io.github.thisisthepy.dsa.agent.widgets.OutlineShape
import io.github.thisisthepy.dsa.agent.widgets.PreviewKinds
import io.github.thisisthepy.dsa.agent.widgets.ViewFacts
import io.github.thisisthepy.dsa.agent.widgets.WidgetDraw
import io.github.thisisthepy.dsa.agent.widgets.WidgetDrawMode
import io.github.thisisthepy.dsa.agent.widgets.WidgetDrawRule
import io.github.thisisthepy.dsa.agent.widgets.WidgetFit
import io.github.thisisthepy.dsa.agent.widgets.WidgetInfo
import io.github.thisisthepy.dsa.agent.widgets.WidgetManager
import io.github.thisisthepy.dsa.agent.widgets.WidgetPlatform
import io.github.thisisthepy.dsa.agent.widgets.WidgetSetup
import io.github.thisisthepy.dsa.agent.widgets.WidgetSize
import io.github.thisisthepy.dsa.agent.widgets.WidgetStore
import io.github.thisisthepy.dsa.agent.widgets.allClear
import io.github.thisisthepy.dsa.control.v1.NodeAction
import io.github.thisisthepy.dsa.control.v1.PointerAction
import io.github.thisisthepy.dsa.control.v1.WidgetPreviewSource
import java.io.ByteArrayOutputStream
import java.util.concurrent.Callable
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.FutureTask
import java.util.concurrent.TimeUnit
import kotlin.math.ceil
import kotlin.math.roundToInt

/**
 * The guest's widget framework, with the agent as its widget host.
 *
 * Each placed widget's view (an AppWidgetHostView, which shows the RemoteViews its app sends)
 * lives in a window of its own: a presentation on a private virtual display of the widget's
 * size, which only the agent can show anything on. Being in a window is what makes the
 * widget's views run, as a clock's ticking and a list's adapter need. The widget's image does
 * not come from that display, though: the agent draws the view itself ([Renderer]).
 *
 * Each picture is drawn in software onto a bitmap when software draws exactly the picture the
 * GPU would, which [WidgetDrawRule] decides from the widget's views before every picture. Then
 * the widget's window draws in software and draws none of the widget ([CaptureRoot]), and the
 * agent's process holds no GPU device, context or color buffers for it. A widget whose views
 * use anything only the GPU renderer draws (a shadow, a clip software cannot match, a bitmap
 * that lives on the GPU, touch feedback while it is touched, and the rest of GpuNeed) is
 * drawn exactly as before: in a window drawn with the GPU, recorded into a render node and
 * drawn with a hardware renderer of its own into an image reader, or in software when the
 * GPU's image comes back with nothing in it. A widget moves between the two by having its
 * drawing replaced, as when it is shrunk to fit. That drawing
 * does not depend on the guest's screen, so a widget keeps drawing while the guest's screen is
 * off and the device dozes, at the low rate a clock needs, without waking anything else.
 *
 * A widget is drawn again only when one of its views asks to be ([CaptureRoot]), and at most
 * as often as its [FrameGate] allows. A clock is drawn once a minute (once a second when it
 * shows seconds) even when nothing asks, so its time stays right should its own ticking stop.
 *
 * A click in a widget runs its PendingIntent on the guest's own display, where apps open as
 * task windows, not on the widget's private display.
 *
 * The framework hands a widget's updates only to a view its host made for that widget ID
 * ([AppWidgetHost.createView]); an update for an ID with no view is dropped with "null
 * listener". Those views live in the agent's process, so each start makes them again for
 * every placed widget, and a widget's view is made before anything else about its drawing,
 * so a window or display that fails to open never leaves the widget deaf. When the window
 * cannot be opened, the widget is drawn without one, in software ([Renderer]).
 *
 * The widget's views are also its accessibility nodes ([WidgetNodes]): while the host watches
 * a widget for a screen reader, its views are read on the main thread as the accessibility
 * framework describes them, with their places in the widget's image, and an action on one (a
 * click on a button) is the view's own accessibility action, as a tap on it would be. Nothing
 * is read while no widget is watched.
 */
class AndroidWidgets(private val context: Context, private val log: Log) : WidgetPlatform, WidgetNodes {
    private val manager = AppWidgetManager.getInstance(context)
    private val host = object : AppWidgetHost(context, HOST_ID) {
        override fun onCreateView(context: Context, appWidgetId: Int, appWidget: AppWidgetProviderInfo?): AppWidgetHostView =
            WidgetView(context) { viewsReplaced(appWidgetId) }
    }
    private val displays = context.getSystemService(DisplayManager::class.java)
    private val main = Handler(Looper.getMainLooper())

    /** The main thread as a [Scheduler], for [IdleRelease]. */
    private val mainScheduler = object : Scheduler {
        override fun post(work: () -> Unit) {
            main.post(work)
        }

        override fun postDelayed(delayMillis: Long, work: () -> Unit) {
            main.postDelayed(work, delayMillis)
        }
    }

    /** Whether the first discard of a widget window's free buffers was logged. Main thread only. */
    private var loggedBufferRelease = false
    private val encoder: Handler by lazy { Handler(HandlerThread("dsa-widget-frames").apply { start() }.looper) }
    private val renderers = ConcurrentHashMap<Int, Renderer>()

    /** Each widget's view, with the density it was made at. Only the main thread uses it. */
    private val views = HashMap<Int, Pair<Int, AppWidgetHostView>>()

    /** How each widget is drawn, kept across the drawings that replace each other. Main thread only. */
    private val drawModes = HashMap<Int, WidgetDrawMode>()

    /**
     * How many widget drawings hold the GPU (a GPU renderer and a window drawn with the GPU).
     * When the last one closes, the agent lets go of the framework renderer's GPU context.
     * Main thread only.
     */
    private var gpuDrawings = 0

    /** The widgets whose failure to draw was logged, so a retry does not log it again. */
    private val warned = HashSet<Int>()
    private var onFrame: (Int, Int, Int, ByteArray) -> Unit = { _, _, _, _ -> }
    private var onFailed: (Int) -> Unit = {}

    @Volatile
    private var onNeeds: (Int, Int, Int) -> Unit = { _, _, _ -> }

    @Volatile
    private var dozing = false

    /** Who hears that a widget's views may have changed, while a widget is watched. */
    @Volatile
    private var nodesChanged: ((Int) -> Unit)? = null

    override fun fitting(needs: (widgetId: Int, widthDp: Int, heightDp: Int) -> Unit) {
        onNeeds = needs
    }

    override fun listen(changed: ((Int) -> Unit)?) {
        nodesChanged = changed
    }

    override fun bounds(widgetId: Int): TaskBounds? =
        renderers[widgetId]?.let { TaskBounds(0, 0, it.size.width, it.size.height) }

    override fun roots(widgetId: Int): List<NodeHandle>? = onMain(null) { renderers[widgetId]?.nodes() }

    /**
     * Runs [work] on the main thread, where the widgets' views live, and waits for it at most
     * [MAIN_WAIT_MILLIS]: [otherwise] when it did not run in time.
     */
    private fun <T> onMain(otherwise: T, waitMillis: Long = MAIN_WAIT_MILLIS, work: () -> T): T {
        if (Looper.myLooper() == Looper.getMainLooper()) return work()
        val task = FutureTask(Callable { work() })
        if (!main.post(task)) return otherwise
        return try {
            task.get(waitMillis, TimeUnit.MILLISECONDS)
        } catch (e: Exception) {
            task.cancel(false)
            otherwise
        }
    }

    /**
     * The node of [view] and of the views in it, [view] being at [left], [top] from the corner
     * of the room the widget is laid out in, which its image shows shrunk by [scale]. [count]
     * counts the nodes made, which stop at [AccessibilityExport.MAX_NODES].
     */
    private fun viewNode(view: View, left: Int, top: Int, scale: Float, count: IntArray): WidgetViewNode {
        count[0]++
        val px = { value: Int -> (value * scale).roundToInt() }
        val bounds = TaskBounds(px(left), px(top), px(left + view.width), px(top + view.height))
        val info = viewInfo(view, bounds)
        val children = if (view is ViewGroup && info.visible) {
            (0 until view.childCount).mapNotNull { i ->
                if (count[0] >= AccessibilityExport.MAX_NODES) return@mapNotNull null
                val child = view.getChildAt(i) ?: return@mapNotNull null
                viewNode(child, left + child.left - view.scrollX, top + child.top - view.scrollY, scale, count)
            }
        } else {
            emptyList()
        }
        return WidgetViewNode(view, info, children)
    }

    /** What [view] says of itself as the accessibility framework describes it, at [bounds]. */
    private fun viewInfo(view: View, bounds: TaskBounds): NodeInfo {
        val visible = view.visibility == View.VISIBLE && view.width > 0 && view.height > 0
        val node = try {
            view.createAccessibilityNodeInfo()
        } catch (e: Exception) {
            return NodeInfo(className = view.javaClass.name, bounds = bounds, visible = visible)
        }
        val ids = node.actionList.map { it.id }.toSet()
        return NodeInfo(
            className = node.className?.toString() ?: view.javaClass.name,
            text = node.text?.toString().orEmpty(),
            description = node.contentDescription?.toString().orEmpty(),
            hint = node.hintText?.toString().orEmpty(),
            viewId = node.viewIdResourceName.orEmpty(),
            stateDescription = node.stateDescription?.toString().orEmpty(),
            bounds = bounds,
            visible = visible,
            checkable = node.isCheckable,
            checked = node.isChecked,
            selected = node.isSelected,
            enabled = node.isEnabled,
            focusable = node.isFocusable,
            focused = node.isFocused,
            scrollable = node.isScrollable,
            clickable = node.isClickable,
            longClickable = node.isLongClickable,
            editable = node.isEditable,
            password = node.isPassword,
            heading = node.isHeading,
            range = node.rangeInfo?.let { RangeInfo(it.min, it.max, it.current) },
            actions = VIEW_ACTIONS.filter { (_, id) -> id in ids }.map { (action, _) -> action },
        )
    }

    /** One view of a widget as an accessibility node, read once on the main thread. */
    private inner class WidgetViewNode(
        private val view: View,
        private val info: NodeInfo,
        private val children: List<WidgetViewNode>,
    ) : NodeHandle {
        // The same view is the same node however often it is read.
        override val key: Any = view

        override fun info(): NodeInfo = info

        override fun children(): List<NodeHandle> = children

        override fun perform(action: NodeAction, text: String): Boolean {
            val id = VIEW_ACTIONS.firstOrNull { it.first == action }?.second ?: return false
            val arguments = if (action == NodeAction.NODE_ACTION_SET_TEXT) {
                Bundle().apply { putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text) }
            } else {
                null
            }
            // A click runs the widget's PendingIntent through the agent's click handler, so
            // what it opens shows as a task window, as after a tap.
            return onMain(false) {
                try {
                    view.performAccessibilityAction(id, arguments)
                } catch (e: Exception) {
                    log.warn("an accessibility action on a widget's view failed", e)
                    false
                }
            }
        }
    }

    override fun start(frame: (Int, Int, Int, ByteArray) -> Unit, changed: () -> Unit, failed: (Int) -> Unit) {
        onFrame = frame
        onFailed = failed
        host.startListening()
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) = changed()
        }
        context.registerReceiver(
            receiver,
            IntentFilter().apply {
                addAction(Intent.ACTION_PACKAGE_ADDED)
                addAction(Intent.ACTION_PACKAGE_REMOVED)
                addAction(Intent.ACTION_PACKAGE_CHANGED)
                addAction(Intent.ACTION_PACKAGE_REPLACED)
                addDataScheme("package")
            },
            Context.RECEIVER_NOT_EXPORTED,
        )
    }

    /**
     * The framework refuses every widget call ("User 0 must be unlocked for widgets to be
     * available") until the user's storage is unlocked, which comes after the agent starts.
     * The broadcast that says it has is the signal to start; the check after registering
     * covers an unlock that came in between, and a look every few seconds covers a broadcast
     * the agent did not get, so a widget the host asks for is never held for good.
     */
    override fun whenReady(ready: () -> Unit) {
        val users = context.getSystemService(UserManager::class.java)
        if (users == null || users.isUserUnlocked) {
            ready()
            return
        }
        val once = java.util.concurrent.atomic.AtomicBoolean(false)
        val receiver = object : BroadcastReceiver() {
            override fun onReceive(context: Context, intent: Intent) {
                if (!once.compareAndSet(false, true)) return
                try {
                    context.unregisterReceiver(this)
                } catch (ignored: IllegalArgumentException) {
                    // Unregistered already.
                }
                ready()
            }
        }
        context.registerReceiver(
            receiver,
            IntentFilter().apply {
                addAction(Intent.ACTION_USER_UNLOCKED)
                addAction(Intent.ACTION_BOOT_COMPLETED)
            },
            Context.RECEIVER_EXPORTED,
        )
        if (users.isUserUnlocked && once.compareAndSet(false, true)) {
            try {
                context.unregisterReceiver(receiver)
            } catch (ignored: IllegalArgumentException) {
                // Unregistered already.
            }
            ready()
            return
        }
        val look = object : Runnable {
            override fun run() {
                if (once.get()) return
                if (!users.isUserUnlocked) {
                    main.postDelayed(this, UNLOCK_LOOK_MILLIS)
                    return
                }
                if (!once.compareAndSet(false, true)) return
                try {
                    context.unregisterReceiver(receiver)
                } catch (ignored: IllegalArgumentException) {
                    // Unregistered already.
                }
                log.info("the user is unlocked, which no broadcast said; starting the widget host")
                ready()
            }
        }
        main.postDelayed(look, UNLOCK_LOOK_MILLIS)
    }

    override fun providers(): List<WidgetInfo> =
        manager.installedProviders.map { describe(it) }.sortedBy { it.label.lowercase() }

    override fun galleryProviders(): List<WidgetInfo> =
        manager.installedProviders.map { describe(it, withPreview = false) }.sortedBy { it.label.lowercase() }

    override fun appIcon(packageName: String): ByteArray {
        val icon = try {
            context.packageManager.getApplicationIcon(packageName)
        } catch (e: PackageManager.NameNotFoundException) {
            return ByteArray(0)
        }
        return drawablePng(icon, WidgetManager.PREVIEW_PIXELS) ?: ByteArray(0)
    }

    /**
     * The providers the last [previewKinds] read, by provider, which [drawPreview] draws from
     * without reading every installed widget again. Only their descriptions: no image.
     */
    @Volatile
    private var previewInfos: Map<String, AppWidgetProviderInfo> = emptyMap()

    override fun previewKinds(providers: List<String>): Map<String, PreviewKinds> {
        val wanted = providers.toSet()
        val infos = manager.installedProviders
            .filter { it.provider.flattenToString() in wanted }
            .associateBy { it.provider.flattenToString() }
        previewInfos = infos
        return infos.mapValues { (_, info) -> PreviewKinds(layout = info.previewLayout != 0, image = info.previewImage != 0) }
    }

    override fun drawPreview(provider: String, source: WidgetPreviewSource, maxPixels: Int): ByteArray? {
        val info = previewInfos[provider]
            ?: manager.installedProviders.firstOrNull { it.provider.flattenToString() == provider }
            ?: return null
        val density = context.resources.displayMetrics.densityDpi
        return when (source) {
            WidgetPreviewSource.WIDGET_PREVIEW_SOURCE_LAYOUT ->
                if (info.previewLayout == 0) null else onMain(null, PREVIEW_WAIT_MILLIS) { drawPreviewLayout(info, maxPixels) }
            WidgetPreviewSource.WIDGET_PREVIEW_SOURCE_IMAGE ->
                if (info.previewImage == 0) null else info.loadPreviewImage(context, density)?.let { drawablePng(it, maxPixels) }
            WidgetPreviewSource.WIDGET_PREVIEW_SOURCE_ICON -> info.loadIcon(context, density)?.let { drawablePng(it, maxPixels) }
            else -> null
        }
    }

    /**
     * The widget's preview layout drawn as Android's launcher draws it: the layout, which the
     * app gives as its preview from Android 12 on, applied as the widget's views to a widget
     * view of its own, laid out at the widget's default size, and drawn shrunk to at most
     * [maxPixels] on a side. The view is laid out at a density of 160, where a dp is a pixel,
     * so its bitmap is never larger than the image sent. The view is registered with no widget
     * host and opens no window, so nothing of it outlives this call. Null when the layout does
     * not apply or draws nothing, so the next source is tried. Runs on the main thread.
     */
    private fun drawPreviewLayout(info: AppWidgetProviderInfo, maxPixels: Int): ByteArray? {
        val (widthDp, heightDp) = defaultSizeDp(info)
        val view = WidgetView(densityContext(PREVIEW_DENSITY_DPI)) {}
        view.setAppWidget(View.NO_ID, info)
        view.updateAppWidget(RemoteViews(info.provider.packageName, info.previewLayout))
        val width = widthDp.coerceIn(1, WidgetManager.MAX_SIDE)
        val height = heightDp.coerceIn(1, WidgetManager.MAX_SIDE)
        view.measure(
            View.MeasureSpec.makeMeasureSpec(width, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(height, View.MeasureSpec.EXACTLY),
        )
        view.layout(0, 0, width, height)
        val scale = minOf(1f, maxPixels.toFloat() / maxOf(width, height))
        val bitmap = Bitmap.createBitmap(
            ceil(width * scale).toInt().coerceAtLeast(1),
            ceil(height * scale).toInt().coerceAtLeast(1),
            Bitmap.Config.ARGB_8888,
        )
        return try {
            bitmap.eraseColor(Color.TRANSPARENT)
            val canvas = Canvas(bitmap)
            canvas.scale(scale, scale)
            view.draw(canvas)
            if (isClear(bitmap)) null else encode(bitmap)
        } finally {
            bitmap.recycle()
        }
    }

    /** The size a widget is placed at, in dp, as [describe] tells the host. */
    private fun defaultSizeDp(info: AppWidgetProviderInfo): Pair<Int, Int> {
        val density = context.resources.displayMetrics.density.takeIf { it > 0f } ?: 1f
        val dp = { px: Int -> ceil(px / density).toInt().coerceAtLeast(0) }
        val minWidth = dp(if (info.minResizeWidth > 0) minOf(info.minResizeWidth, info.minWidth) else info.minWidth)
        val minHeight = dp(if (info.minResizeHeight > 0) minOf(info.minResizeHeight, info.minHeight) else info.minHeight)
        val width = WidgetInfo.launcherSide(dp(info.minWidth), info.targetCellWidth, dp(info.maxResizeWidth))
        val height = WidgetInfo.launcherSide(dp(info.minHeight), info.targetCellHeight, dp(info.maxResizeHeight))
        return maxOf(width, minWidth) to maxOf(height, minHeight)
    }

    override fun placedIds(): List<Int> = host.appWidgetIds.toList()

    override fun info(widgetId: Int): WidgetInfo? = manager.getAppWidgetInfo(widgetId)?.let(::describe)

    override fun allocate(): Int = host.allocateAppWidgetId()

    override fun bind(widgetId: Int, provider: String): Boolean {
        val component = ComponentName.unflattenFromString(provider) ?: return false
        return manager.bindAppWidgetIdIfAllowed(widgetId, component)
    }

    override fun delete(widgetId: Int) {
        main.post {
            renderers.remove(widgetId)?.close()
            views.remove(widgetId)
            warned.remove(widgetId)
            drawModes.remove(widgetId)
        }
        host.deleteAppWidgetId(widgetId)
    }

    override fun configure(widgetId: Int, done: (WidgetSetup) -> Unit) {
        WidgetConfigureActivity.start(context, widgetId, done)
    }

    override fun redraw(widgetId: Int, size: WidgetSize) {
        // Without its renderer the widget is drawn as new, and its next image goes out.
        main.post { renderers.remove(widgetId)?.close() }
        show(widgetId, size)
    }

    override fun show(widgetId: Int, size: WidgetSize) {
        main.post {
            try {
                val old = renderers[widgetId]
                if (old != null && old.size == size) return@post
                renderers.remove(widgetId)
                old?.close()
                val info = manager.getAppWidgetInfo(widgetId)
                if (info == null) {
                    log.warn("widget $widgetId has no app; it is not drawn")
                    return@post
                }
                // The view first: from here on the widget's updates reach the agent.
                val view = viewOf(widgetId, info, size.densityDpi)
                renderers[widgetId] = Renderer(widgetId, size, view, gpu = startsWithGpu(widgetId, view))
                if (warned.remove(widgetId)) log.info("widget $widgetId draws again")
            } catch (e: Exception) {
                renderers.remove(widgetId)?.close()
                if (warned.add(widgetId)) log.warn("drawing widget $widgetId failed; trying again", e)
                onFailed(widgetId)
            }
        }
    }

    /**
     * Draws the widget of [renderer] shrunk to [scale], so its views, which reach past its
     * size, show whole: its views are laid out in a room larger by as much. Runs on the main
     * thread; a renderer replaced in the meantime is left alone.
     */
    private fun refit(renderer: Renderer, scale: Float) {
        val id = renderer.id
        if (renderers[id] !== renderer) return
        val view = views[id]?.second ?: return
        try {
            renderers.remove(id)
            renderer.close()
            (view.parent as? ViewGroup)?.removeView(view)
            renderers[id] = Renderer(id, renderer.size, view, scale, renderer.gpu)
        } catch (e: Exception) {
            renderers.remove(id)?.close()
            log.warn("drawing widget $id shrunk to fit failed; trying again", e)
            onFailed(id)
        }
    }

    /** The drawing state of widget [id], made when it has none. Main thread only. */
    private fun modeOf(id: Int): WidgetDrawMode = drawModes.getOrPut(id) { WidgetDrawMode() }

    /** The app of widget [id] sent new views: they are judged anew and drawn. Main thread. */
    private fun viewsReplaced(id: Int) {
        drawModes[id]?.viewsReplaced()
        renderers[id]?.requestCapture()
    }

    /**
     * Whether a new drawing of widget [id] starts with the GPU. A view not laid out yet has no
     * outline to judge, so its clip is judged at its first picture, which moves the widget to
     * the GPU then if it needs it.
     */
    private fun startsWithGpu(id: Int, view: AppWidgetHostView): Boolean {
        val laidOut = view.width > 0 && view.height > 0
        val needs = WidgetDrawRule.needs(viewFacts(view), touching = false)
            .filter { laidOut || it != GpuNeed.OUTLINE_CLIP }
            .toSet()
        return modeOf(id).choose(needs) == WidgetDraw.GPU
    }

    /**
     * Replaces the drawing [renderer] with one drawn with the GPU ([gpu]) or in software, of the
     * same view, size and scale, laid out at once so that a touch can go straight to it. Null
     * when [renderer] was replaced meanwhile or the new drawing failed. Main thread.
     */
    private fun switchDrawing(renderer: Renderer, gpu: Boolean): Renderer? {
        val id = renderer.id
        if (renderers[id] !== renderer) return null
        val view = views[id]?.second ?: return null
        return try {
            renderers.remove(id)
            renderer.close()
            (view.parent as? ViewGroup)?.removeView(view)
            Renderer(id, renderer.size, view, renderer.scale, gpu).also {
                renderers[id] = it
                it.layOutNow()
            }
        } catch (e: Exception) {
            renderers.remove(id)?.close()
            log.warn("moving widget $id to drawing ${if (gpu) "with the GPU" else "in software"} failed; trying again", e)
            onFailed(id)
            null
        }
    }

    /**
     * A widget drawing that held the GPU closed. When it was the last, the framework renderer's
     * GPU context goes 10 seconds after its last renderer is freed, and a renderer is freed
     * only by a garbage collection, which this process may not run for a long time. So one is
     * asked for once the closed window is gone. Main thread.
     */
    private fun gpuClosed() {
        gpuDrawings--
        if (gpuDrawings > 0) return
        main.postDelayed({
            if (gpuDrawings == 0) encoder.post { Runtime.getRuntime().gc() }
        }, GPU_RELEASE_DELAY_MILLIS)
    }

    /**
     * What each view of the widget [root] shows that matters for choosing its renderer: the
     * views that show, from the widget's own view (depth 0) down. Main thread.
     */
    private fun viewFacts(root: View): List<ViewFacts> {
        val facts = ArrayList<ViewFacts>()
        val outline = Outline()
        val rect = Rect()
        fun visit(view: View, depth: Int) {
            if (view.visibility != View.VISIBLE) return
            val drawn = DrawnDrawables()
            for (drawable in drawablesOf(view)) drawn.inspect(drawable, 0)
            facts += ViewFacts(
                depth = depth,
                z = view.z,
                clipToOutline = view.clipToOutline,
                outline = if (view.clipToOutline) outlineShape(view, outline, rect) else OutlineShape.None,
                alpha = view.alpha * view.transitionAlpha,
                overlappingRendering = view.hasOverlappingRendering(),
                hasLayer = view.layerType != View.LAYER_TYPE_NONE,
                rotated = view.rotation != 0f || view.rotationX != 0f || view.rotationY != 0f,
                // A flipper animates each of its flips: judged as animating all along, so it
                // does not move between the two renderers at every flip.
                animating = view.animation?.let { !it.hasEnded() } == true ||
                    (view is ViewAnimator && (view.inAnimation != null || view.outAnimation != null)) ||
                    (view is AdapterViewAnimator && (view.inAnimation != null || view.outAnimation != null)),
                hardwareBitmap = drawn.hardwareBitmap,
                gainmap = drawn.gainmap,
                animatedDrawable = drawn.animated,
                textShadow = view is TextView && view.shadowRadius > 0f && Color.alpha(view.shadowColor) != 0,
                ripple = drawn.ripple,
                feedbackActive = drawn.rippleActive || (view is AbsListView && stretched(view)),
                scrolls = view is AbsListView || view is AdapterViewAnimator,
            )
            if (view is ViewGroup) {
                for (i in 0 until view.childCount) view.getChildAt(i)?.let { visit(it, depth + 1) }
            }
        }
        try {
            visit(root, 0)
        } catch (e: RuntimeException) {
            // Views that cannot be read are not judged to be safe for software.
            log.warn("reading the views of a widget failed; drawing it with the GPU", e)
            facts += ViewFacts(depth = 0, hardwareBitmap = true)
        }
        return facts
    }

    /**
     * Whether [list] is stretched past its end right now, as when a fling reaches it after the
     * touch has settled. Its edge effects are not in the SDK; when they cannot be read, the
     * list counts as stretched, so it is drawn with the GPU.
     */
    private fun stretched(list: AbsListView): Boolean = try {
        EDGE_FIELDS.any { name ->
            val field = AbsListView::class.java.getDeclaredField(name).apply { isAccessible = true }
            (field.get(list) as? android.widget.EdgeEffect)?.isFinished == false
        }
    } catch (e: ReflectiveOperationException) {
        true
    } catch (e: RuntimeException) {
        true
    }

    /** Every drawable [view] draws, as far as the SDK shows them. */
    private fun drawablesOf(view: View): List<Drawable?> {
        val drawables = mutableListOf(view.background, view.foreground)
        when (view) {
            is ImageView -> drawables += view.drawable
            is ProgressBar -> drawables += view.currentDrawable
            is AbsListView -> {
                drawables += view.selector
                if (view is ListView) drawables += view.divider
            }
        }
        if (view is TextView) {
            drawables += view.compoundDrawables
            drawables += view.compoundDrawablesRelative
        }
        if (view is CompoundButton) drawables += view.buttonDrawable
        if (view is Switch) {
            drawables += view.thumbDrawable
            drawables += view.trackDrawable
        }
        return drawables
    }

    /** What a view's drawables hold that only the GPU renderer draws exactly. */
    private class DrawnDrawables {
        var hardwareBitmap = false
        var gainmap = false
        var animated = false
        var ripple = false
        var rippleActive = false

        fun inspect(drawable: Drawable?, depth: Int) {
            if (drawable == null || depth > MAX_DRAWABLE_DEPTH) return
            when (drawable) {
                is AnimatedVectorDrawable, is AnimatedImageDrawable -> animated = true
                is BitmapDrawable -> {
                    val bitmap: Bitmap? = drawable.bitmap
                    if (bitmap != null && bitmap.config == Bitmap.Config.HARDWARE) hardwareBitmap = true
                    if (bitmap != null && bitmap.hasGainmap()) gainmap = true
                }
                is AdaptiveIconDrawable -> {
                    inspect(drawable.background, depth + 1)
                    inspect(drawable.foreground, depth + 1)
                }
            }
            if (drawable is RippleDrawable) {
                ripple = true
                val state = drawable.state
                if (FEEDBACK_STATES.any { it in state }) rippleActive = true
            }
            if (drawable is LayerDrawable) {
                for (i in 0 until drawable.numberOfLayers) inspect(drawable.getDrawable(i), depth + 1)
            }
            if (drawable is DrawableContainer) inspect(drawable.current, depth + 1)
            if (drawable is DrawableWrapper) inspect(drawable.drawable, depth + 1)
        }

        private companion object {
            const val MAX_DRAWABLE_DEPTH = 8

            /** The states in which a ripple shows. */
            val FEEDBACK_STATES = intArrayOf(
                android.R.attr.state_pressed,
                android.R.attr.state_focused,
                android.R.attr.state_hovered,
            )
        }
    }

    /**
     * The widget's view, made and registered with the framework when it has none at
     * [densityDpi]. Making it again replaces the framework's listener for the widget ID.
     */
    private fun viewOf(widgetId: Int, info: AppWidgetProviderInfo, densityDpi: Int): AppWidgetHostView {
        views[widgetId]?.let { (density, view) ->
            if (density == densityDpi) {
                (view.parent as? ViewGroup)?.removeView(view)
                return view
            }
        }
        val view = host.createView(densityContext(densityDpi), widgetId, info)
        routeClicksToTheMainDisplay(view)
        view.setPadding(0, 0, 0, 0)
        views[widgetId] = densityDpi to view
        return view
    }

    /** The agent's context at [densityDpi], which a widget's layouts are inflated with. */
    private fun densityContext(densityDpi: Int): Context {
        val configuration = Configuration(context.resources.configuration)
        configuration.densityDpi = densityDpi
        return context.createConfigurationContext(configuration)
    }

    /**
     * Tells the app of widget [id] its size, the size of its window in dp ([WidgetFit.told]),
     * through the widget's options. `AppWidgetHostView.updateAppWidgetSize` is not used: it
     * takes a launcher's padding off the size, which this view does not have. The options are
     * left as they are when they say this size already, so drawing the widget again, as when it
     * is shrunk to fit, does not make its app send its views again.
     */
    private fun tellSize(id: Int, view: AppWidgetHostView, size: WidgetSize) {
        val told = WidgetFit.told(size.widthDp, size.heightDp)
        val sizes = arrayListOf(SizeF(told.widthDp.toFloat(), told.heightDp.toFloat()))
        val current = try {
            manager.getAppWidgetOptions(id)
        } catch (e: Exception) {
            null
        }
        if (current != null &&
            current.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH) == told.widthDp &&
            current.getInt(AppWidgetManager.OPTION_APPWIDGET_MAX_WIDTH) == told.widthDp &&
            current.getInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT) == told.heightDp &&
            current.getInt(AppWidgetManager.OPTION_APPWIDGET_MAX_HEIGHT) == told.heightDp &&
            current.getParcelableArrayList(AppWidgetManager.OPTION_APPWIDGET_SIZES, SizeF::class.java) == sizes
        ) {
            return
        }
        val options = Bundle()
        options.putInt(AppWidgetManager.OPTION_APPWIDGET_MIN_WIDTH, told.widthDp)
        options.putInt(AppWidgetManager.OPTION_APPWIDGET_MAX_WIDTH, told.widthDp)
        options.putInt(AppWidgetManager.OPTION_APPWIDGET_MIN_HEIGHT, told.heightDp)
        options.putInt(AppWidgetManager.OPTION_APPWIDGET_MAX_HEIGHT, told.heightDp)
        options.putParcelableArrayList(AppWidgetManager.OPTION_APPWIDGET_SIZES, sizes)
        view.updateAppWidgetOptions(options)
    }

    override fun pointer(widgetId: Int, action: PointerAction, pointerId: Int, x: Float, y: Float) {
        main.post {
            var renderer = renderers[widgetId] ?: return@post
            val mode = modeOf(widgetId)
            when (action) {
                PointerAction.POINTER_ACTION_DOWN -> {
                    mode.touchDown()
                    // A ripple or a list's stretch is drawn by the GPU renderer, so a widget
                    // that shows one moves to the GPU before the touch reaches its views.
                    if (!renderer.gpu && renderer.touchNeedsGpu()) {
                        renderer = switchDrawing(renderer, gpu = true) ?: return@post
                    }
                }
                PointerAction.POINTER_ACTION_UP, PointerAction.POINTER_ACTION_CANCEL -> {
                    mode.touchUp(SystemClock.uptimeMillis())
                    // Judged again once the feedback has settled, to go back to software.
                    main.postDelayed({ renderers[widgetId]?.requestCapture() }, WidgetDrawMode.TOUCH_SETTLE_MILLIS + 1)
                }
                else -> {}
            }
            renderer.pointer(action, x, y)
        }
    }

    override fun dozing(dozing: Boolean) {
        this.dozing = dozing
        main.post { for (renderer in renderers.values) renderer.gate.dozing = dozing }
    }

    /**
     * A widget as a gallery shows it, with its preview unless [withPreview] is false. The
     * framework gives its sizes in this display's pixels.
     */
    private fun describe(info: AppWidgetProviderInfo, withPreview: Boolean = true): WidgetInfo {
        val density = context.resources.displayMetrics.density.takeIf { it > 0f } ?: 1f
        val dp = { px: Int -> ceil(px / density).toInt().coerceAtLeast(0) }
        val minWidth = dp(if (info.minResizeWidth > 0) minOf(info.minResizeWidth, info.minWidth) else info.minWidth)
        val minHeight = dp(if (info.minResizeHeight > 0) minOf(info.minResizeHeight, info.minHeight) else info.minHeight)
        // Placed as a launcher places it: in whole cells that hold its minimum, not at the
        // bare minimum, which leaves its text no room to spare.
        val (defaultWidth, defaultHeight) = defaultSizeDp(info)
        return WidgetInfo(
            provider = info.provider.flattenToString(),
            packageName = info.provider.packageName,
            label = info.loadLabel(context.packageManager)?.toString().orEmpty(),
            previewPng = if (withPreview) preview(info) else ByteArray(0),
            minWidthDp = minWidth,
            minHeightDp = minHeight,
            defaultWidthDp = defaultWidth,
            defaultHeightDp = defaultHeight,
            maxWidthDp = dp(info.maxResizeWidth),
            maxHeightDp = dp(info.maxResizeHeight),
            resizeMode = info.resizeMode and (AppWidgetProviderInfo.RESIZE_HORIZONTAL or AppWidgetProviderInfo.RESIZE_VERTICAL),
            needsConfiguration = WidgetInfo.needsSetup(info.configure != null, info.widgetFeatures),
            appLabel = appLabel(info.provider.packageName),
            reconfigurable = WidgetInfo.canSetUpAgain(info.configure != null, info.widgetFeatures),
        )
    }

    /** The name of the app [packageName], as the launcher shows it; empty when unknown. */
    private fun appLabel(packageName: String): String = try {
        val pm = context.packageManager
        pm.getApplicationLabel(pm.getApplicationInfo(packageName, 0)).toString()
    } catch (e: PackageManager.NameNotFoundException) {
        ""
    }

    /**
     * The widget's preview image, else its app's icon, as a PNG within the gallery's limits:
     * what the plain list carries. A widget whose app gives only a preview layout shows its
     * icon here; a gallery by app asks for the drawn layout instead ([drawPreview]).
     */
    private fun preview(info: AppWidgetProviderInfo): ByteArray {
        val density = context.resources.displayMetrics.densityDpi
        val drawable: Drawable = try {
            info.loadPreviewImage(context, density) ?: info.loadIcon(context, density)
        } catch (e: Exception) {
            null
        } ?: return ByteArray(0)
        val png = drawablePng(drawable, WidgetManager.PREVIEW_PIXELS) ?: return ByteArray(0)
        return if (png.size <= WidgetManager.MAX_PREVIEW_BYTES) png else ByteArray(0)
    }

    /** [drawable] drawn at its own size, shrunk to at most [maxPixels] on a side, as a PNG. */
    private fun drawablePng(drawable: Drawable, maxPixels: Int): ByteArray? = try {
        val w = drawable.intrinsicWidth.takeIf { it > 0 } ?: maxPixels
        val h = drawable.intrinsicHeight.takeIf { it > 0 } ?: maxPixels
        val scale = minOf(1f, maxPixels.toFloat() / maxOf(w, h))
        val bw = (w * scale).toInt().coerceAtLeast(1)
        val bh = (h * scale).toInt().coerceAtLeast(1)
        val bitmap = Bitmap.createBitmap(bw, bh, Bitmap.Config.ARGB_8888)
        try {
            drawable.setBounds(0, 0, bw, bh)
            drawable.draw(Canvas(bitmap))
            encode(bitmap)
        } finally {
            bitmap.recycle()
        }
    } catch (e: Exception) {
        log.warn("drawing a widget's preview or an app's icon failed", e)
        null
    }

    /**
     * The root of a widget's window: it hears when any view in it needs drawing again.
     *
     * A window drawn with the GPU ([drawsInWindow]) draws the widget as it always did. A
     * window drawn in software draws none of the widget, only [drawPicture] does: the window's
     * drawing is never shown, the widget would be drawn twice for each picture, and a bitmap
     * that lives on the GPU would end the agent's process from inside the window's drawing.
     *
     * In a window drawn in software a view's change reaches its parents through
     * [invalidateChildInParent]; [onDescendantInvalidated] is called only in a window drawn
     * with the GPU. Both are heard.
     *
     * FrameLayout's constructor calls requestLayout() before this class's own fields are set,
     * so the callback is read through a field that is still null at that point.
     */
    internal class CaptureRoot(
        context: Context,
        private val drawsInWindow: Boolean,
        invalidated: () -> Unit,
    ) : FrameLayout(context) {
        private val listener: (() -> Unit)? = invalidated

        /** Whether [drawPicture] is drawing. */
        private var picturing = false

        /** Draws the widget's views onto [canvas], for the widget's picture. */
        fun drawPicture(canvas: Canvas) {
            picturing = true
            try {
                draw(canvas)
            } finally {
                picturing = false
            }
        }

        override fun dispatchDraw(canvas: Canvas) {
            if (drawsInWindow || picturing) super.dispatchDraw(canvas)
        }

        @Deprecated("Deprecated in Java")
        override fun invalidateChildInParent(location: IntArray?, dirty: Rect?): ViewParent? {
            listener?.invoke()
            return super.invalidateChildInParent(location, dirty)
        }

        override fun onDescendantInvalidated(child: View, target: View) {
            super.onDescendantInvalidated(child, target)
            listener?.invoke()
        }

        override fun invalidate() {
            super.invalidate()
            listener?.invoke()
        }

        override fun requestLayout() {
            super.requestLayout()
            listener?.invoke()
        }
    }

    /**
     * A widget's view as the agent makes it: it says when its app sent new views, which is
     * the one sign of an update that reaches a view with no window. Its callback is read the
     * same guarded way, in case the view's constructor reaches an override first.
     */
    internal class WidgetView(context: Context, updated: () -> Unit) : AppWidgetHostView(context) {
        private val listener: (() -> Unit)? = updated

        /**
         * Set only while the agent draws the widget's picture in software: it hears a drawing
         * of the app's views that failed. AppWidgetHostView would otherwise catch the failure
         * and replace the widget with its error view; the agent draws the views with the GPU
         * instead.
         */
        var softwarePicture: ((RuntimeException) -> Unit)? = null

        private val outline = Outline()
        private val rect = Rect()
        private val path = Path()
        private val before = Matrix()

        /**
         * Draws the app's root view. In a software picture, a view that clips to its outline is
         * clipped here as the GPU renderer clips it, since software drawing does not: in the
         * view's own place and transform, a rounded outline with an antialiased round rectangle
         * and a square one with a plain rectangle ([WidgetDrawRule.clipOp]). The clip is taken
         * off when the view is drawn. Drawing with the GPU, and any other software drawing (a
         * preview), is left exactly as it is.
         */
        override fun drawChild(canvas: Canvas, child: View, drawingTime: Long): Boolean {
            val failed = softwarePicture
            if (failed == null || canvas.isHardwareAccelerated) return super.drawChild(canvas, child, drawingTime)
            val saved = canvas.save()
            return try {
                clipToOutline(canvas, child)
                super.drawChild(canvas, child, drawingTime)
            } catch (e: RuntimeException) {
                failed(e)
                false
            } finally {
                canvas.restoreToCount(saved)
            }
        }

        @Suppress("DEPRECATION")
        private fun clipToOutline(canvas: Canvas, child: View) {
            if (!child.clipToOutline) return
            val op = WidgetDrawRule.clipOp(true, outlineShape(child, outline, rect)) ?: return
            // The GPU renderer clips in the view's own coordinates, after moving to its place
            // and applying its transform; so does this, and then puts the matrix back as it was.
            canvas.getMatrix(before)
            canvas.translate(child.left.toFloat(), child.top.toFloat())
            val transform = child.matrix
            if (!transform.isIdentity) canvas.concat(transform)
            if (op.antiAlias) {
                path.reset()
                path.addRoundRect(
                    op.left.toFloat(),
                    op.top.toFloat(),
                    op.right.toFloat(),
                    op.bottom.toFloat(),
                    op.radius,
                    op.radius,
                    Path.Direction.CW,
                )
                canvas.clipPath(path)
            } else {
                canvas.clipRect(op.left, op.top, op.right, op.bottom)
            }
            canvas.setMatrix(before)
        }

        override fun updateAppWidget(remoteViews: RemoteViews?) {
            super.updateAppWidget(remoteViews)
            listener?.invoke()
        }

        /**
         * What the view shows when the app's views cannot be shown, as for a while after
         * the app is stopped: nothing, rather than the framework's error card, so the host
         * keeps the widget's last image until the app draws again.
         */
        override fun getErrorView(): View = View(context)

        /**
         * Android pads a widget's view by 8 dp on each side, as a launcher's grid does, each
         * time it is given its widget, which the framework does again when the widget's app
         * changes. The agent's window is the widget's own size, so the view has no padding:
         * with it the content was laid out 16 dp smaller than the window each way.
         */
        override fun setAppWidget(appWidgetId: Int, info: AppWidgetProviderInfo?) {
            super.setAppWidget(appWidgetId, info)
            setPadding(0, 0, 0, 0)
        }
    }

    /** The window a widget's views run in: a presentation on a private display of its size. */
    private class WidgetWindow(
        private val presentation: Presentation,
        private val display: VirtualDisplay,
        private val reader: ImageReader,
        private val idleBuffers: IdleRelease,
    ) {
        fun close(log: Log, id: Int) {
            idleBuffers.close()
            try {
                presentation.dismiss()
            } catch (e: Exception) {
                log.warn("closing the window of widget $id failed", e)
            }
            display.release()
            reader.close()
        }
    }

    /**
     * Gives back the buffers of a widget window's display that [reader] holds no image of. They
     * stay with the reader between the widget's frames, and SurfaceFlinger, which composes into
     * them, holds them as well; discarding them here makes SurfaceFlinger forget them too. The
     * next frame allocates one again.
     */
    private fun discardFreeBuffers(id: Int, reader: ImageReader) {
        try {
            reader.discardFreeBuffers()
        } catch (e: IllegalStateException) {
            // The reader closed with its window.
            return
        }
        if (!loggedBufferRelease) {
            loggedBufferRelease = true
            log.info(
                "widget windows give back their display's free buffers once they draw nothing for " +
                    "${WINDOW_BUFFERS_IDLE_MILLIS / 1000} s (first: widget $id)",
            )
        }
    }

    /**
     * Opens [root] in a window of [width] by [height] pixels at [densityDpi], drawn with the
     * GPU when [hardware] is true (the agent's own windows draw in software otherwise); null,
     * with the reason logged, when it cannot be.
     */
    private fun openWindow(id: Int, width: Int, height: Int, densityDpi: Int, root: View, hardware: Boolean): WidgetWindow? {
        var reader: ImageReader? = null
        var display: VirtualDisplay? = null
        var presentation: Presentation? = null
        var idleBuffers: IdleRelease? = null
        return try {
            val opened = ImageReader.newInstance(width, height, PixelFormat.RGBA_8888, 2)
            reader = opened
            val idle = IdleRelease(mainScheduler, SystemClock::uptimeMillis, WINDOW_BUFFERS_IDLE_MILLIS) {
                discardFreeBuffers(id, opened)
            }
            idleBuffers = idle
            // The window's own drawing is not used; its buffers are given straight back, and the
            // free ones once the widget draws nothing for a while.
            opened.setOnImageAvailableListener({ r ->
                r.acquireLatestImage()?.close()
                idle.used()
            }, main)
            display = displays.createVirtualDisplay("dsa-widget-$id", width, height, densityDpi, opened.surface, 0)
                ?: error("Android made no display for the widget")
            presentation = Presentation(context, display.display)
            // A widget drawn with the GPU keeps the window it always had, whose views draw
            // through their render nodes: that is what clips them to their outlines and draws
            // their shadows in the GPU's picture.
            if (hardware) presentation.window?.addFlags(WindowManager.LayoutParams.FLAG_HARDWARE_ACCELERATED)
            presentation.window?.setBackgroundDrawable(ColorDrawable(Color.TRANSPARENT))
            presentation.setContentView(root)
            presentation.show()
            WidgetWindow(presentation, display, opened, idle)
        } catch (e: Exception) {
            idleBuffers?.close()
            try {
                presentation?.dismiss()
            } catch (ignored: Exception) {
                // The window is closed below in any case.
            }
            (root.parent as? ViewGroup)?.removeView(root)
            display?.release()
            reader?.close()
            log.warn("the window of widget $id did not open; drawing it without one, in software", e)
            null
        }
    }

    /**
     * One widget's drawing, of the [view] already registered for it. Lives on the main thread.
     * The view runs in a window of its own when one opens; without one it is drawn again each
     * time its app sends new views, and a clock at each tick.
     *
     * A drawing is either in software ([gpu] false) or with the GPU. In software, the window
     * draws in software and none of the widget, and each picture is drawn in software onto a
     * bitmap ([captureInSoftware]); nothing of the GPU is held. With the GPU, everything is as
     * it always was: a window drawn with the GPU, and each picture recorded into a render node
     * and drawn by a hardware renderer of this drawing's own ([GpuFrame]). Before each picture
     * the widget's views are judged ([WidgetDrawRule]); when they need the other kind, this
     * drawing is replaced by one of that kind, which draws the picture instead.
     *
     * The view is laid out in [layoutWidth] by [layoutHeight] pixels and drawn shrunk by
     * [scale] into the widget's image: the widget's own size at a scale of 1, and a larger room
     * when its views reach past its size, so none of them is cut off ([WidgetFit]).
     */
    private inner class Renderer(
        val id: Int,
        val size: WidgetSize,
        private val view: AppWidgetHostView,
        val scale: Float = 1f,
        val gpu: Boolean,
    ) {
        val gate = FrameGate().also { it.dozing = dozing }
        private val width = size.width
        private val height = size.height
        private val layoutWidth = WidgetFit.layoutSide(width, scale)
        private val layoutHeight = WidgetFit.layoutSide(height, scale)
        private val root = CaptureRoot(densityContext(size.densityDpi), drawsInWindow = gpu) { requestCapture() }.also {
            it.addView(view, FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT))
        }

        /** The GPU renderer of a drawing with the GPU; none in software, and none once closed. */
        private var frame: GpuFrame? = if (gpu) GpuFrame() else null

        // Opened last, so nothing after it can fail and leave the window open.
        private val window: WidgetWindow? = openWindow(id, layoutWidth, layoutHeight, size.densityDpi, root, hardware = gpu)

        /** Whether this renderer asked to be replaced by one that shrinks the widget further. */
        private var refitting = false

        /** Whether this renderer asked to be replaced by one of the other kind. */
        private var switching = false

        /**
         * Whether this drawing with the GPU draws in software after all, as it always did:
         * set when its window did not open, or when the GPU's image of it came back with
         * nothing in it, which a widget never draws.
         */
        @Volatile
        private var software = gpu && window == null
        private var captureScheduled = false
        private var tickScheduled = false
        private var closed = false
        private var downTime = 0L

        init {
            if (gpu) gpuDrawings++
            tellSize(id, view, size)
            requestCapture()
        }

        /** Sends [pixels] as the widget's image, once, and frees them. */
        private fun send(pixels: Bitmap) {
            val png = try {
                encode(pixels)
            } catch (e: Exception) {
                log.warn("encoding the image of widget $id failed", e)
                null
            } finally {
                pixels.recycle()
            }
            if (png != null) onFrame(id, width, height, png)
        }

        /** The widget's views as accessibility nodes, in pixels of its image. Main thread. */
        fun nodes(): List<NodeHandle> = listOf(viewNode(view, 0, 0, scale, intArrayOf(0)))

        /** Whether a touch on the widget's views shows feedback that only the GPU renderer draws. */
        fun touchNeedsGpu(): Boolean = WidgetDrawRule.touchNeedsGpu(viewFacts(view))

        fun requestCapture() {
            if (closed || captureScheduled) return
            // A watched widget's tree is read again once its views have changed.
            nodesChanged?.invoke(id)
            captureScheduled = true
            main.postDelayed({
                captureScheduled = false
                capture()
            }, gate.delay(SystemClock.uptimeMillis()))
        }

        private fun capture() {
            if (closed || refitting || switching) return
            gate.taken(SystemClock.uptimeMillis())
            val whole = try {
                layOut()
                fits()
            } catch (e: Exception) {
                log.warn("laying widget $id out failed", e)
                return
            }
            if (!whole) return
            val toGpu = wantsGpu()
            if (toGpu != gpu) {
                // To the GPU at once, so no picture is drawn inexactly. Back to software only
                // when no touch is under way: replacing the drawing moves the views to another
                // window, which ends a touch.
                if (toGpu || !modeOf(id).touching(SystemClock.uptimeMillis())) {
                    moveTo(toGpu)
                    return
                }
            }
            if (gpu) captureWithGpu() else captureInSoftware()
            scheduleTick()
        }

        /** Whether the widget's views, as they are now, are drawn with the GPU. */
        private fun wantsGpu(): Boolean {
            val mode = modeOf(id)
            val needs = WidgetDrawRule.needs(viewFacts(view), mode.touching(SystemClock.uptimeMillis()))
            val wanted = mode.choose(needs) == WidgetDraw.GPU
            if (wanted && !gpu && needs.isNotEmpty()) log.info("widget $id draws with the GPU: its views need ${needs.joinToString()}")
            return wanted
        }

        /** Asks for this drawing to be replaced by one with the GPU ([toGpu]) or in software. */
        private fun moveTo(toGpu: Boolean) {
            switching = true
            if (!toGpu) log.info("widget $id draws in software again")
            main.post { switchDrawing(this, toGpu) }
        }

        /** Lays the widget's views out now, as a picture does, so that a touch finds them in place. */
        fun layOutNow() = layOut()

        private fun layOut() {
            if (root.isLayoutRequested || root.width != layoutWidth || root.height != layoutHeight) {
                root.measure(
                    View.MeasureSpec.makeMeasureSpec(layoutWidth, View.MeasureSpec.EXACTLY),
                    View.MeasureSpec.makeMeasureSpec(layoutHeight, View.MeasureSpec.EXACTLY),
                )
                root.layout(0, 0, layoutWidth, layoutHeight)
            }
        }

        /**
         * Whether the widget's views, as laid out, show whole. When one reaches past the room
         * they are laid out in, the host is told the size the content needs, and unless the
         * widget is shrunk as far as it goes, it is drawn again shrunk to fit, by a renderer
         * that takes this one's place: this image, which would cut it off, is never sent.
         */
        private fun fits(): Boolean {
            // Left, top, right and bottom of what the views cover, from the root's corner.
            val bounds = intArrayOf(Int.MAX_VALUE, Int.MAX_VALUE, Int.MIN_VALUE, Int.MIN_VALUE)
            val room = intArrayOf(layoutWidth, layoutHeight)
            for (i in 0 until root.childCount) {
                val child = root.getChildAt(i)
                boundsOf(child, child.left, child.top, bounds, room)
            }
            if (bounds[0] > bounds[2] || bounds[1] > bounds[3]) return true
            // Views cut off at the top or the left count as much as those cut off at the far
            // side: Android centres a widget's content, so it overflows both ways at once.
            val spanWidth = WidgetFit.span(layoutWidth, bounds[0], bounds[2])
            val spanHeight = WidgetFit.span(layoutHeight, bounds[1], bounds[3])
            if (spanWidth <= layoutWidth && spanHeight <= layoutHeight) return true
            // The need along a side the views fit is the widget's own size there, in the dp
            // the host gave, so a side that fits never creeps up by its rounding.
            val density = size.densityDpi
            val needWidth = if (spanWidth > layoutWidth) WidgetFit.dpOf(spanWidth, density) else size.widthDp
            val needHeight = if (spanHeight > layoutHeight) WidgetFit.dpOf(spanHeight, density) else size.heightDp
            onNeeds(id, needWidth, needHeight)
            val wanted = scale * WidgetFit.scale(layoutWidth, layoutHeight, spanWidth, spanHeight)
            if (wanted >= scale - 0.001f || scale <= WidgetFit.MIN_SCALE) return true
            val next = wanted.coerceAtLeast(WidgetFit.MIN_SCALE)
            log.info(
                "widget $id: its views span ${spanWidth}x$spanHeight pixels " +
                    "(from ${bounds[0]},${bounds[1]} to ${bounds[2]},${bounds[3]}), past its ${layoutWidth}x$layoutHeight; " +
                    "drawing it shrunk to ${"%.2f".format(next)} until its window holds it",
            )
            refitting = true
            main.post { refit(this, next) }
            return false
        }

        /**
         * Draws the picture in software onto a bitmap that starts fully transparent, so what
         * the widget leaves undrawn stays see-through on the desktop, and sends it. When
         * software fails to draw the views (a bitmap that lives on the GPU, found only while
         * drawing), nothing is sent: the views are drawn with the GPU until their app sends
         * new ones.
         */
        private fun captureInSoftware() {
            val bitmap = try {
                Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
            } catch (e: Exception) {
                log.warn("drawing widget $id failed", e)
                return
            }
            var failure: Exception? = null
            val hooked = view as? WidgetView
            try {
                hooked?.softwarePicture = { e -> failure = failure ?: e }
                bitmap.setHasAlpha(true)
                bitmap.eraseColor(Color.TRANSPARENT)
                val canvas = Canvas(bitmap)
                if (scale < 1f) canvas.scale(scale, scale)
                root.drawPicture(canvas)
            } catch (e: Exception) {
                if (failure == null) failure = e
            } finally {
                hooked?.softwarePicture = null
            }
            val failed = failure
            if (failed != null) {
                bitmap.recycle()
                log.info("software could not draw widget $id (${failed.message}); drawing it with the GPU until its app sends new views")
                modeOf(id).softwareFailed()
                moveTo(true)
                return
            }
            if (isClear(bitmap)) {
                // Nothing to show yet, or the app's views went: the host keeps the last image.
                bitmap.recycle()
                return
            }
            encoder.post { send(bitmap) }
        }

        /** Draws the picture with the GPU, exactly as every widget was drawn before. */
        private fun captureWithGpu() {
            val frame = frame
            if (software || frame == null) {
                captureFallback()
                return
            }
            try {
                frame.draw()
            } catch (e: Exception) {
                log.warn("drawing widget $id with the GPU failed; drawing it in software", e)
                captureFallback()
            }
        }

        /** The GPU's image came back clear: a drawing in software says whether it should have. */
        private fun checkClearImage() {
            if (closed || software) return
            val drawn = drawFallback() ?: return
            if (isClear(drawn)) {
                // The widget shows nothing yet; the host keeps what it showed before.
                drawn.recycle()
                return
            }
            software = true
            log.warn("the GPU's image of widget $id came back empty though the widget shows something; drawing it in software from now on")
            encoder.post { send(drawn) }
        }

        /** Draws a widget meant for the GPU without it, for a view the hardware renderer cannot take. */
        private fun captureFallback() {
            val bitmap = drawFallback() ?: return
            if (isClear(bitmap)) {
                // Nothing to show yet, or the app's views went: the host keeps the last image.
                bitmap.recycle()
                return
            }
            encoder.post { send(bitmap) }
        }

        /**
         * A widget meant for the GPU drawn in software onto a bitmap with an alpha channel that
         * starts fully transparent, so what the widget leaves undrawn stays see-through.
         */
        private fun drawFallback(): Bitmap? = try {
            val bitmap = Bitmap.createBitmap(width, height, Bitmap.Config.ARGB_8888)
            bitmap.setHasAlpha(true)
            bitmap.eraseColor(Color.TRANSPARENT)
            val canvas = Canvas(bitmap)
            if (scale < 1f) canvas.scale(scale, scale)
            root.draw(canvas)
            bitmap
        } catch (e: Exception) {
            log.warn("drawing widget $id failed", e)
            null
        }

        /**
         * The GPU's renderer of a widget drawn with the GPU: its views recorded into a render
         * node and drawn into an image reader, whose image is read back and sent.
         */
        private inner class GpuFrame {
            private val captureReader = ImageReader.newInstance(
                width,
                height,
                PixelFormat.RGBA_8888,
                2,
                HardwareBuffer.USAGE_CPU_READ_OFTEN or HardwareBuffer.USAGE_GPU_COLOR_OUTPUT or HardwareBuffer.USAGE_GPU_SAMPLED_IMAGE,
            )
            private val node = RenderNode("dsa-widget-$id").also { it.setPosition(0, 0, width, height) }
            private val renderer = HardwareRenderer().also {
                // A hardware renderer draws opaque unless told otherwise, and then the alpha it
                // leaves in the buffer means nothing: the host would show the widget see-through.
                it.isOpaque = false
                it.setSurface(captureReader.surface)
                it.setContentRoot(node)
            }

            init {
                captureReader.setOnImageAvailableListener({ reader ->
                    val image = reader.acquireLatestImage() ?: return@setOnImageAvailableListener
                    val pixels = try {
                        readBack(image)
                    } catch (e: Exception) {
                        log.warn("reading the image of widget $id failed", e)
                        null
                    } finally {
                        image.close()
                    }
                    if (pixels == null) return@setOnImageAvailableListener
                    if (isClear(pixels)) {
                        pixels.recycle()
                        // Either the widget shows nothing yet (its app has not sent its views),
                        // or the GPU's drawing did not reach this image. A drawing in software
                        // tells which; only the second makes the widget draw in software.
                        main.post { checkClearImage() }
                        return@setOnImageAvailableListener
                    }
                    send(pixels)
                }, encoder)
            }

            fun draw() {
                val canvas = node.beginRecording(width, height)
                try {
                    canvas.drawColor(Color.TRANSPARENT, PorterDuff.Mode.CLEAR)
                    if (scale < 1f) canvas.scale(scale, scale)
                    root.draw(canvas)
                } finally {
                    node.endRecording()
                }
                renderer.createRenderRequest().syncAndDraw()
            }

            /**
             * The GPU's image, read back through the GPU: the image wrapped as a hardware bitmap
             * and copied, which the renderer does with a GPU read. Mapping the buffer for the
             * CPU instead shows nothing on a guest whose graphics driver keeps the buffer's
             * contents on the host, and the widget then looked empty.
             */
            private fun readBack(image: android.media.Image): Bitmap? {
                val buffer = image.hardwareBuffer
                if (buffer != null) {
                    try {
                        val wrapped = Bitmap.wrapHardwareBuffer(buffer, null)
                        if (wrapped != null) {
                            val copy = wrapped.copy(Bitmap.Config.ARGB_8888, false)
                            wrapped.recycle()
                            if (copy != null) return copy
                        }
                    } finally {
                        buffer.close()
                    }
                }
                val plane = image.planes[0]
                val stride = plane.rowStride / plane.pixelStride
                val full = Bitmap.createBitmap(stride, height, Bitmap.Config.ARGB_8888)
                full.copyPixelsFromBuffer(plane.buffer)
                if (stride == width) return full
                return Bitmap.createBitmap(full, 0, 0, width, height).also { full.recycle() }
            }

            fun close() {
                renderer.destroy()
                encoder.post { captureReader.close() }
            }
        }

        /** Draws a clock again at its next second or minute, whatever its own ticking does. */
        private fun scheduleTick() {
            if (tickScheduled || closed) return
            val clocks = mutableListOf<View>()
            collectClocks(root, clocks)
            if (clocks.isEmpty()) return
            val seconds = clocks.any { clock ->
                clock is TextClock && (clock.format24Hour?.contains('s') == true || clock.format12Hour?.contains('s') == true)
            }
            tickScheduled = true
            main.postDelayed({
                tickScheduled = false
                if (closed) return@postDelayed
                for (clock in clocks) refresh(clock)
                requestCapture()
            }, FrameGate.untilNextTick(System.currentTimeMillis(), seconds))
        }

        fun pointer(action: PointerAction, x: Float, y: Float) {
            val now = SystemClock.uptimeMillis()
            val motion = when (action) {
                PointerAction.POINTER_ACTION_DOWN -> MotionEvent.ACTION_DOWN.also { downTime = now }
                PointerAction.POINTER_ACTION_MOVE -> MotionEvent.ACTION_MOVE
                PointerAction.POINTER_ACTION_UP -> MotionEvent.ACTION_UP
                PointerAction.POINTER_ACTION_CANCEL -> MotionEvent.ACTION_CANCEL
                else -> return
            }
            // The widget is drawn shrunk by its scale, so a point in its image is that much
            // further from the corner of the room its views are laid out in.
            val event = MotionEvent.obtain(downTime, now, motion, x / scale, y / scale, 0)
            event.source = InputDevice.SOURCE_TOUCHSCREEN
            try {
                root.dispatchTouchEvent(event)
            } finally {
                event.recycle()
            }
        }

        fun close() {
            if (closed) return
            closed = true
            window?.close(log, id)
            root.removeAllViews()
            frame?.close()
            // Dropped, so the renderer can be freed even while a posted tick still holds this drawing.
            frame = null
            if (gpu) gpuClosed()
        }
    }

    /** Whether [bitmap] shows nothing: every pixel's alpha is zero. */
    private fun isClear(bitmap: Bitmap): Boolean {
        val buffer = java.nio.ByteBuffer.allocate(bitmap.rowBytes * bitmap.height)
        bitmap.copyPixelsToBuffer(buffer)
        buffer.rewind()
        return allClear(buffer, bitmap.width, bitmap.height, bitmap.rowBytes)
    }

    private fun encode(bitmap: Bitmap): ByteArray =
        ByteArrayOutputStream().also { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }.toByteArray()

    /**
     * Grows [bounds] (left, top, right and bottom) to take in [view] and the views in it, in
     * pixels from the corner of the widget's root, [view] being at [left], [top] from it: a
     * view laid out above or left of the root reaches below zero. Views that do not show take
     * no room. A list is not looked into: it lays out only the rows that show, and the last of
     * them is meant to be cut off by the list's own edge.
     *
     * A view that its parent cuts off inside the room, as an app's own rounded card cuts its
     * picture, is drawn as its app means it, so only as much of it counts as the parent shows
     * ([WidgetFit.clipEdge]). A parent's edge at or past the room's edge is the widget's own
     * edge, and what reaches past it counts whole.
     */
    private fun boundsOf(
        view: View,
        left: Int,
        top: Int,
        bounds: IntArray,
        room: IntArray,
        clip: IntArray = intArrayOf(Int.MIN_VALUE, Int.MIN_VALUE, Int.MAX_VALUE, Int.MAX_VALUE),
    ) {
        if (view.visibility != View.VISIBLE || view.width <= 0 || view.height <= 0) return
        val right = left + view.width
        val bottom = top + view.height
        if (right <= clip[0] || bottom <= clip[1] || left >= clip[2] || top >= clip[3]) return
        bounds[0] = minOf(bounds[0], maxOf(left, clip[0]))
        bounds[1] = minOf(bounds[1], maxOf(top, clip[1]))
        bounds[2] = maxOf(bounds[2], minOf(right, clip[2]))
        bounds[3] = maxOf(bounds[3], minOf(bottom, clip[3]))
        if (view !is ViewGroup || view is AdapterView<*>) return
        val inner = if (view.clipChildren) {
            intArrayOf(
                WidgetFit.clipEdge(clip[0], left, 0, low = true),
                WidgetFit.clipEdge(clip[1], top, 0, low = true),
                WidgetFit.clipEdge(clip[2], right, room[0], low = false),
                WidgetFit.clipEdge(clip[3], bottom, room[1], low = false),
            )
        } else {
            clip
        }
        for (i in 0 until view.childCount) {
            val child = view.getChildAt(i)
            boundsOf(child, left + child.left - view.scrollX, top + child.top - view.scrollY, bounds, room, inner)
        }
    }

    private fun collectClocks(view: View, into: MutableList<View>) {
        if (view is TextClock || view is AnalogClock) into += view
        if (view is ViewGroup) for (i in 0 until view.childCount) collectClocks(view.getChildAt(i), into)
    }

    /** Makes a clock read the time now: setting its format or time zone again does that. */
    private fun refresh(clock: View) {
        try {
            when (clock) {
                is TextClock -> {
                    clock.format12Hour = clock.format12Hour
                    clock.format24Hour = clock.format24Hour
                }
                is AnalogClock -> clock.timeZone = clock.timeZone
            }
        } catch (e: Exception) {
            log.warn("refreshing a clock in a widget failed", e)
        }
    }

    /**
     * A widget's click runs its PendingIntent with the launch options of the view it is in,
     * which name the widget's private display. The agent's own handler opens it on the
     * guest's display instead, so the app shows as a task window. The handler interface is
     * not in the SDK; when it cannot be set, the framework's own handler stays.
     */
    private fun routeClicksToTheMainDisplay(view: AppWidgetHostView) {
        try {
            val handlerType = Class.forName("android.widget.RemoteViews\$InteractionHandler")
            val handler = java.lang.reflect.Proxy.newProxyInstance(handlerType.classLoader, arrayOf(handlerType)) { proxy, method, args ->
                when (method.name) {
                    "onInteraction" -> {
                        val clicked = args[0] as View
                        val pending = args[1] as PendingIntent
                        val response = args[2]
                        launch(clicked, pending, response)
                    }
                    "hashCode" -> System.identityHashCode(proxy)
                    "equals" -> proxy === args?.get(0)
                    "toString" -> "dsa widget click handler"
                    else -> null
                }
            }
            AppWidgetHostView::class.java.getMethod("setInteractionHandler", handlerType).invoke(view, handler)
        } catch (e: ReflectiveOperationException) {
            log.warn("cannot route widget clicks to the guest's display; an app a widget opens may not show", e)
        }
    }

    private fun launch(clicked: View, pending: PendingIntent, response: Any?): Boolean = try {
        val pair = response?.javaClass?.getMethod("getLaunchOptions", View::class.java)?.invoke(response, clicked)
            as? android.util.Pair<*, *>
        val fillIn = pair?.first as? Intent
        val options = (pair?.second as? ActivityOptions) ?: ActivityOptions.makeBasic()
        options.launchDisplayId = Display.DEFAULT_DISPLAY
        options.setPendingIntentBackgroundActivityStartMode(ActivityOptions.MODE_BACKGROUND_ACTIVITY_START_ALLOWED)
        pending.send(context, 0, fillIn, null, null, null, options.toBundle())
        true
    } catch (e: Exception) {
        log.warn("running a widget's click failed", e)
        true
    }

    private companion object {
        const val HOST_ID = WIDGET_HOST_ID

        /** How often the widget host looks whether the user is unlocked, until it is. */
        const val UNLOCK_LOOK_MILLIS = 5_000L

        /** The longest a read of a widget's views, or an action on one, waits for the main thread. */
        const val MAIN_WAIT_MILLIS = 500L

        /**
         * The longest drawing one preview layout waits for the main thread: inflating an app's
         * layout the first time loads its resources, which takes longer than a read of views.
         */
        const val PREVIEW_WAIT_MILLIS = 3_000L

        /** The density a preview layout is laid out at: 160, where a dp is one pixel. */
        const val PREVIEW_DENSITY_DPI = 160

        /**
         * How long after the last widget drawing with the GPU closes the agent asks for a
         * garbage collection, so the closed window's renderer is gone first.
         */
        const val GPU_RELEASE_DELAY_MILLIS = 2_000L

        /**
         * How long a widget window draws nothing before its display's free buffers are given
         * back: longer than a clock that shows seconds waits between frames (and than the frame
         * gate's second while the guest dozes), so such a widget keeps its buffers, while one
         * that changes once a minute gives them back between changes.
         */
        const val WINDOW_BUFFERS_IDLE_MILLIS = 5_000L

        /** A list's edge effects, at its top and its bottom. */
        val EDGE_FIELDS = listOf("mEdgeGlowTop", "mEdgeGlowBottom")

        /** The node actions a widget's view can do, as the accessibility framework names them. */
        val VIEW_ACTIONS = listOf(
            NodeAction.NODE_ACTION_CLICK to AccessibilityNodeInfo.ACTION_CLICK,
            NodeAction.NODE_ACTION_LONG_CLICK to AccessibilityNodeInfo.ACTION_LONG_CLICK,
            NodeAction.NODE_ACTION_SET_TEXT to AccessibilityNodeInfo.ACTION_SET_TEXT,
            NodeAction.NODE_ACTION_SCROLL_FORWARD to AccessibilityNodeInfo.ACTION_SCROLL_FORWARD,
            NodeAction.NODE_ACTION_SCROLL_BACKWARD to AccessibilityNodeInfo.ACTION_SCROLL_BACKWARD,
            NodeAction.NODE_ACTION_FOCUS to AccessibilityNodeInfo.ACTION_FOCUS,
            NodeAction.NODE_ACTION_ACCESSIBILITY_FOCUS to AccessibilityNodeInfo.ACTION_ACCESSIBILITY_FOCUS,
            NodeAction.NODE_ACTION_SELECT to AccessibilityNodeInfo.ACTION_SELECT,
        )
    }
}

/**
 * The outline [view]'s provider gives it now, read into [outline] and [rect], as the view
 * gives it to its render node: emptied, opaque, then filled in by the provider.
 */
private fun outlineShape(view: View, outline: Outline, rect: Rect): OutlineShape {
    val provider = view.outlineProvider ?: return OutlineShape.None
    outline.setEmpty()
    outline.alpha = 1f
    try {
        provider.getOutline(view, outline)
    } catch (e: RuntimeException) {
        return OutlineShape.Other
    }
    if (outline.isEmpty || !outline.getRect(rect)) return OutlineShape.Other
    return OutlineShape.RoundRect(rect.left, rect.top, rect.right, rect.bottom, outline.radius)
}

/** The agent's widget host ID; the framework keeps the agent's widgets under it. */
internal const val WIDGET_HOST_ID = 0x0D5A

/** The size each widget was last drawn at, in the agent's preferences. */
class AndroidWidgetStore(context: Context) : WidgetStore {
    private val preferences = context.getSharedPreferences("widgets", Context.MODE_PRIVATE)

    override fun sizes(): Map<Int, WidgetSize> = preferences.all.mapNotNull { (key, value) ->
        val id = key.toIntOrNull() ?: return@mapNotNull null
        val parts = (value as? String)?.split(',')?.mapNotNull(String::toIntOrNull) ?: return@mapNotNull null
        if (parts.size != 5) return@mapNotNull null
        id to WidgetSize(parts[0], parts[1], parts[2], parts[3], parts[4])
    }.toMap()

    override fun save(widgetId: Int, size: WidgetSize) {
        preferences.edit()
            .putString(widgetId.toString(), "${size.width},${size.height},${size.densityDpi},${size.widthDp},${size.heightDp}")
            .apply()
    }

    override fun remove(widgetId: Int) {
        preferences.edit().remove(widgetId.toString()).apply()
        needed.edit().remove(widgetId.toString()).apply()
    }

    /** What each widget's content needs, apart from the sizes, which keep their own format. */
    private val needed = context.getSharedPreferences("widget-needs", Context.MODE_PRIVATE)

    override fun needs(): Map<Int, Pair<Int, Int>> = needed.all.mapNotNull { (key, value) ->
        val id = key.toIntOrNull() ?: return@mapNotNull null
        val parts = (value as? String)?.split(',')?.mapNotNull(String::toIntOrNull) ?: return@mapNotNull null
        if (parts.size != 2) return@mapNotNull null
        id to (parts[0] to parts[1])
    }.toMap()

    override fun saveNeed(widgetId: Int, widthDp: Int, heightDp: Int) {
        needed.edit().putString(widgetId.toString(), "$widthDp,$heightDp").apply()
    }
}
