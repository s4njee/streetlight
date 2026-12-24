package dev.streetlight.android

import android.Manifest
import android.content.pm.PackageManager
import android.annotation.SuppressLint
import androidx.compose.foundation.Image
import androidx.compose.foundation.border
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.lazy.grid.GridCells
import androidx.compose.foundation.lazy.grid.LazyVerticalGrid
import androidx.compose.foundation.lazy.grid.items
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.ui.draw.clip
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.ImageBitmap
import androidx.compose.ui.layout.ContentScale
import android.content.Intent
import android.media.MediaCodecList
import android.os.Build
import android.os.Bundle
import androidx.activity.ComponentActivity
import androidx.activity.SystemBarStyle
import androidx.activity.compose.setContent
import androidx.activity.enableEdgeToEdge
import androidx.activity.viewModels
import androidx.activity.compose.BackHandler
import androidx.activity.compose.rememberLauncherForActivityResult
import androidx.activity.result.contract.ActivityResultContracts
import androidx.compose.material3.LinearProgressIndicator
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.WindowManager
import androidx.compose.runtime.DisposableEffect
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.horizontalScroll
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.material3.Button
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.DropdownMenu
import androidx.compose.material3.DropdownMenuItem
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.TextButton
import androidx.compose.ui.Alignment
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.heightIn
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.HorizontalDivider
import androidx.compose.material3.FilterChip
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Scaffold
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.material3.darkColorScheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.semantics.clearAndSetSemantics
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.dp
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

// Adapt Blackbird's design tokens to native Compose without a runtime web dependency.
private val Canvas = Color(0xFF101214)
private val Chrome = Color(0xFF15181B)
private val Panel = Color(0xFF1A1E22)
private val Rule = Color(0xFF33383E)
private val TextPrimary = Color(0xFFE8EAED)
private val Muted = Color(0xFFB6BBC1)
private val Amber = Color(0xFFF59E0B)
private val RecordRed = Color(0xFFC62828)
private val Colors = darkColorScheme(primary = Amber, background = Canvas, surface = Panel,
    onPrimary = Canvas, onBackground = TextPrimary, onSurface = TextPrimary, onSurfaceVariant = Muted)

class MainActivity : ComponentActivity() {
    internal val viewer by viewModels<ViewerModel>()
    private var pairing by mutableStateOf<PairingLink?>(null)

    override fun onNewIntent(intent: android.content.Intent) {
        super.onNewIntent(intent)
        if (viewer.phase == ViewerModel.Phase.Idle) pairing = intent.dataString?.let(PairingLink::parse)
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        // Not again when Android recreates the activity.
        if (savedInstanceState == null) pairing = intent?.dataString?.let(PairingLink::parse)
        // Streetlight uses its dark palette even if Android's system theme is light.
        val darkBars = SystemBarStyle.dark(android.graphics.Color.TRANSPARENT)
        enableEdgeToEdge(statusBarStyle = darkBars, navigationBarStyle = darkBars)
        setContent {
            pairing?.let { link ->
                androidx.compose.material3.AlertDialog(onDismissRequest = { pairing = null },
                    title = { Text("Pair with this computer?") },
                    text = { Text("The link is for “${link.name}” at ${link.address}. Only go on if you just opened it from your own computer’s code.") },
                    confirmButton = { TextButton(onClick = { pairing = null; viewer.accept(link.text) }) { Text("Pair") } },
                    dismissButton = { TextButton(onClick = { pairing = null }) { Text("Cancel") } })
            }
            val viewing = viewer.phase == ViewerModel.Phase.Viewing
            var immersive by remember { mutableStateOf(false) }
            DisposableEffect(viewing) {
                if (viewing) window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
                onDispose { if (viewing) window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON) }
            }
            LaunchedEffect(immersive) {
                val controller = WindowCompat.getInsetsController(window, window.decorView)
                if (immersive) {
                    controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
                    controller.hide(WindowInsetsCompat.Type.systemBars())
                } else {
                    controller.systemBarsBehavior = WindowInsetsControllerCompat.BEHAVIOR_DEFAULT
                    controller.show(WindowInsetsCompat.Type.systemBars())
                }
            }
            MaterialTheme(colorScheme = Colors) { Viewer(viewer, immersive) { immersive = it } }
        }
    }

    override fun onStart() {
        super.onStart()
        viewer.pad.resume(viewer.dataDir)
    }

    override fun onStop() {
        viewer.windowFocusChanged(false)
        super.onStop()
        if (!isChangingConfigurations) {
            viewer.stopDiscovery()
            if (viewer.phase != ViewerModel.Phase.Idle) viewer.disconnect()
            viewer.pad.pause()
        }
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        viewer.windowFocusChanged(hasFocus)
    }

    // Controllers go to the host whatever has focus, while the viewer controls it. Lint flags
    // androidx's restricted override of this public Activity method, not a restricted API.
    @SuppressLint("RestrictedApi")
    override fun dispatchKeyEvent(event: KeyEvent): Boolean =
        viewer.controllers.key(event) || super.dispatchKeyEvent(event)

    override fun dispatchGenericMotionEvent(event: MotionEvent): Boolean =
        viewer.controllers.motion(event) || super.dispatchGenericMotionEvent(event)
}

@Composable
private fun Viewer(model: ViewerModel, fullscreen: Boolean, setFullscreen: (Boolean) -> Unit) {
    val context = LocalContext.current
    var diagnostics by remember { mutableStateOf(false) }
    var report by remember { mutableStateOf<String?>(null) }
    val showReport: () -> Unit = {
        model.pauseControl()
        report = model.diagnosticReport()
    }
    var controlsRevealed by remember { mutableStateOf(false) }
    var viewport by remember { mutableStateOf<RemoteViewport?>(null) }
    val phase = model.phase
    LaunchedEffect(phase) {
        if (phase !in listOf(ViewerModel.Phase.Viewing, ViewerModel.Phase.Starting, ViewerModel.Phase.Reconnecting)) {
            controlsRevealed = false
            setFullscreen(false)
        }
    }
    if (model.pad.host != null) {
        BackHandler { model.pad.close() }
        Scaffold(containerColor = Canvas) { insets ->
            RemotePadScreen(model.pad, Modifier.fillMaxSize().padding(insets)) { model.pad.retry(model.dataDir) }
        }
        return
    }
    BackHandler(enabled = diagnostics || phase != ViewerModel.Phase.Idle) {
        when {
            diagnostics -> diagnostics = false
            fullscreen -> { model.pauseControl(); controlsRevealed = false; setFullscreen(false) }
            else -> model.disconnect()
        }
    }
    Scaffold(containerColor = Canvas) { insets ->
        Column(Modifier.fillMaxSize().padding(insets)) {
            if (!fullscreen) Surface(color = Chrome) {
                Row(Modifier.fillMaxWidth().padding(horizontal = 20.dp, vertical = 8.dp),
                    horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
                    Text("Streetlight", style = MaterialTheme.typography.titleMedium)
                    if (phase != ViewerModel.Phase.Idle) {
                        TextButton(onClick = model::disconnect, enabled = phase != ViewerModel.Phase.Stopping) {
                            Text(if (phase == ViewerModel.Phase.Viewing) "Disconnect" else "Cancel")
                        }
                    } else {
                        TextButton(onClick = { diagnostics = !diagnostics }) {
                            Text(if (diagnostics) "Back to connect" else "Device info")
                        }
                    }
                }
            }
            HorizontalDivider(color = Rule)
            val spec = model.viewportSpec
            if (spec != null && phase in listOf(ViewerModel.Phase.Viewing, ViewerModel.Phase.Starting, ViewerModel.Phase.Reconnecting)) {
                Box(Modifier.fillMaxWidth().weight(1f).background(Color.Black), contentAlignment = Alignment.Center) {
                    AndroidView(factory = { context ->
                        TouchControls(context, RemoteViewport(context, spec, model).also { viewport = it }, model)
                    }, modifier = Modifier.fillMaxSize(), onReset = null, onRelease = {
                        if (viewport === it.viewport) viewport = null
                    }, update = { it.viewport.sync(spec); it.sync(model.touchLayout, model.touchShown, model.touchEditing) })
                    if (model.touchEditing) TouchEditor(model)
                    if (phase != ViewerModel.Phase.Viewing || model.metrics.presented == 0) {
                        Box(Modifier.matchParentSize().background(Color.Black), contentAlignment = Alignment.Center) {
                            Text(when (phase) {
                                ViewerModel.Phase.Reconnecting -> "Reconnecting in ${model.retrySeconds} s…"
                                ViewerModel.Phase.Starting -> "Starting the picture…"
                                else -> "Waiting for a picture…"
                            }, color = Muted)
                        }
                    }
                    model.health?.takeIf { model.showHealth }?.let { now ->
                        Column(Modifier.align(Alignment.TopStart).padding(start = 10.dp, end = 10.dp, top = if (model.recording == null) 10.dp else 44.dp)
                            .widthIn(max = 340.dp).background(Color(0xB8000000), RoundedCornerShape(6.dp)).padding(8.dp)) {
                            now.lines.forEach { Text(it, color = Color.White, style = MaterialTheme.typography.labelMedium) }
                            now.problem?.let { Text(it, color = Color.White, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium) }
                        }
                    }
                    model.recording?.let { now ->
                        // While it records, a red mark stays over the picture (DESK-15).
                        Text(now.mark, color = Color.White, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium,
                            modifier = Modifier.align(Alignment.TopStart).padding(10.dp)
                                .background(RecordRed, RoundedCornerShape(5.dp)).padding(horizontal = 8.dp, vertical = 4.dp))
                    }
                    if (model.microphoneOn) {
                        Text("Microphone on", color = Color.White, fontWeight = FontWeight.Bold, style = MaterialTheme.typography.labelMedium,
                            modifier = Modifier.align(Alignment.TopCenter).padding(10.dp)
                                .background(RecordRed, RoundedCornerShape(5.dp)).padding(horizontal = 8.dp, vertical = 4.dp))
                    }
                    model.recordingNote?.let { note ->
                        Text(note, color = Color.White, style = MaterialTheme.typography.labelMedium,
                            modifier = Modifier.align(Alignment.BottomCenter).padding(12.dp)
                                .background(Color(0xCC000000), RoundedCornerShape(6.dp)).padding(8.dp))
                    }
                    if (fullscreen) {
                        Surface(Modifier.align(if (model.touchShown) Alignment.TopCenter else Alignment.TopEnd), color = Chrome) {
                            Row {
                                if (model.controlling) TextButton(onClick = model::pauseControl,
                                    modifier = Modifier.semantics { contentDescription = "Pause control" }) {
                                    Text("Pause", Modifier.clearAndSetSemantics {})
                                }
                                TextButton(onClick = {
                                    if (!controlsRevealed) model.pauseControl()
                                    controlsRevealed = !controlsRevealed
                                }, modifier = Modifier.semantics {
                                    contentDescription = if (controlsRevealed) "Hide controls" else "Controls"
                                }) { Text(if (controlsRevealed) "Hide" else "Controls", Modifier.clearAndSetSemantics {}) }
                                TextButton(onClick = {
                                    model.pauseControl()
                                    controlsRevealed = false
                                    setFullscreen(false)
                                }, modifier = Modifier.semantics { contentDescription = "Exit full screen" }) {
                                    Text("Exit", Modifier.clearAndSetSemantics {})
                                }
                            }
                        }
                    }
                }
                if (phase == ViewerModel.Phase.Viewing && (!fullscreen || controlsRevealed)) {
                    SessionStrip(model, viewport, showReport, fullscreen) {
                        if (!model.touchShown) model.pauseControl()
                        controlsRevealed = false
                        setFullscreen(!fullscreen)
                    }
                }
            } else {
                Column(Modifier.weight(1f).fillMaxWidth().verticalScroll(rememberScrollState()).padding(20.dp),
                    verticalArrangement = Arrangement.spacedBy(16.dp)) {
                    if (diagnostics) {
                        BringUp()
                        Button(onClick = showReport) { Text("Preview diagnostic report") }
                    } else when (phase) {
                        ViewerModel.Phase.Idle -> {
                            Text("Connect to a computer", style = MaterialTheme.typography.headlineSmall)
                            Text("Enter a Streetlight host address, or paste its pairing link. New connections start view-only.", color = Muted)
                            OutlinedTextField(value = model.address, onValueChange = { model.address = it },
                                label = { Text("Host address") }, placeholder = { Text("hostname or IP:port") },
                                modifier = Modifier.fillMaxWidth(), singleLine = true,
                                keyboardOptions = KeyboardOptions(keyboardType = KeyboardType.Uri, imeAction = ImeAction.Go),
                                keyboardActions = KeyboardActions(onGo = { model.connect() }))
                            Button(onClick = model::connect, enabled = model.address.isNotBlank()) { Text("Connect") }
                            model.error?.let { Text(it, color = MaterialTheme.colorScheme.error) }
                            Computers(model)
                        }
                        ViewerModel.Phase.Pairing -> {
                            Text("Approve pairing", style = MaterialTheme.typography.headlineSmall)
                            Text("Enter this PIN on ${model.hostName ?: "the host"} and approve the tablet.", color = Muted)
                            Text(model.pin.orEmpty(), color = Amber, style = MaterialTheme.typography.displaySmall,
                                fontFamily = FontFamily.Monospace)
                        }
                        ViewerModel.Phase.ChooseDisplay -> {
                            Text("Choose a display", style = MaterialTheme.typography.headlineSmall)
                            model.error?.let { Text(it, color = Muted) }
                            model.displays.forEach { display ->
                                Button(onClick = { model.selectDisplay(display) }) {
                                    Text(listOf(display.label, display.detail).filter(String::isNotBlank).joinToString(" · "))
                                }
                            }
                            TextButton(onClick = model::refreshDisplayChoices) { Text("Refresh displays") }
                        }
                        ViewerModel.Phase.Busy -> {
                            Text("Someone is using ${model.hostName ?: "this computer"}", style = MaterialTheme.typography.headlineSmall)
                            Text("Another viewer has this desktop now. You can ask them to let you watch: they're asked on " +
                                "their screen, and can later hand you control.", color = Muted)
                            Button(onClick = model::askToWatch) { Text("Ask to watch") }
                        }
                        ViewerModel.Phase.Asking -> {
                            Text("Asking to watch", style = MaterialTheme.typography.headlineSmall)
                            Text("Waiting for the viewer in control of ${model.hostName ?: "the host"} to answer. They have a minute.",
                                color = Muted)
                        }
                        ViewerModel.Phase.Connecting, ViewerModel.Phase.Starting, ViewerModel.Phase.Reconnecting,
                        ViewerModel.Phase.Stopping, ViewerModel.Phase.Viewing -> {
                            Text(when (phase) {
                                ViewerModel.Phase.Connecting -> "Connecting"
                                ViewerModel.Phase.Stopping -> "Disconnecting"
                                ViewerModel.Phase.Reconnecting -> "Reconnecting to the saved host"
                                else -> "Starting the desktop"
                            }, style = MaterialTheme.typography.headlineSmall)
                            Text(model.hostName ?: model.address, color = Muted)
                            if (phase == ViewerModel.Phase.Reconnecting) {
                                Text("Next attempt in ${model.retrySeconds} s. Input stays off after reconnect.", color = Muted)
                            }
                        }
                    }
                }
            }
        }
    }
    report?.let { text ->
        AlertDialog(
            onDismissRequest = { report = null },
            title = { Text("Diagnostic report") },
            text = {
                Column(Modifier.heightIn(max = 300.dp).verticalScroll(rememberScrollState()),
                    verticalArrangement = Arrangement.spacedBy(12.dp)) {
                    Text("This report omits host addresses, pairing data, screen contents, and input.")
                    Text(text, fontFamily = FontFamily.Monospace, style = MaterialTheme.typography.bodySmall)
                }
            },
            confirmButton = {
                TextButton(onClick = {
                    report = null
                    val intent = Intent(Intent.ACTION_SEND).setType("text/plain")
                        .putExtra(Intent.EXTRA_SUBJECT, "Streetlight Android diagnostic report")
                        .putExtra(Intent.EXTRA_TEXT, text)
                    context.startActivity(Intent.createChooser(intent, "Share diagnostic report"))
                }) { Text("Share report") }
            },
            dismissButton = { TextButton(onClick = { report = null }) { Text("Close") } },
        )
    }
}

/** The bar that changes the on-screen controller (GAME-6), over the picture */
@Composable private fun TouchEditor(model: ViewerModel) {
    var adding by remember { mutableStateOf(false) }
    var gyro by remember { mutableStateOf(false) }
    val layout = model.touchLayout
    val selected = model.touchSelected
    fun resize(by: Float) {
        model.touchLayout = layout.copy(controls = layout.controls.map {
            if (it.control == selected) it.copy(size = (it.size * by).coerceIn(0.5f, 2.5f)) else it
        })
    }
    Surface(color = Chrome, shape = RoundedCornerShape(12.dp)) {
        Column(Modifier.padding(12.dp), horizontalAlignment = Alignment.CenterHorizontally) {
            Text(TouchLayout.name(selected) ?: "Drag a control to move it")
            Row {
                TextButton(enabled = selected != null, onClick = { resize(1 / 1.15f) }) { Text("Smaller") }
                TextButton(enabled = selected != null, onClick = { resize(1.15f) }) { Text("Larger") }
                TextButton(enabled = selected != null, onClick = {
                    model.touchLayout = layout.copy(controls = layout.controls.filter { it.control != selected })
                    model.touchSelected = null
                }) { Text("Hide") }
            }
            Row {
                Box {
                    TextButton(onClick = { adding = true }) { Text("Show") }
                    DropdownMenu(expanded = adding, onDismissRequest = { adding = false }) {
                        TouchLayout.all.filter { (control) -> layout.controls.none { it.control == control } }.forEach { (control, _, name) ->
                            DropdownMenuItem(text = { Text(name) }, onClick = {
                                adding = false
                                model.touchLayout = layout.copy(controls = layout.controls + TouchLayout.Place(control, 200f, 200f))
                                model.touchSelected = control
                            })
                        }
                    }
                }
                Box {
                    TextButton(onClick = { gyro = true }) { Text("Gyro aiming") }
                    DropdownMenu(expanded = gyro, onDismissRequest = { gyro = false }) {
                        TouchLayout.Gyro.entries.forEach { choice ->
                            DropdownMenuItem(text = { Text(choice.label + if (layout.gyro == choice) " (selected)" else "") },
                                onClick = { gyro = false; model.touchLayout = layout.copy(gyro = choice) })
                        }
                        HorizontalDivider(color = Rule)
                        listOf(0.5f, 1f, 1.5f, 2f, 3f).forEach { speed ->
                            DropdownMenuItem(text = { Text("Speed $speed×" + if (layout.gyroSpeed == speed) " (selected)" else "") },
                                onClick = { gyro = false; model.touchLayout = layout.copy(gyroSpeed = speed) })
                        }
                    }
                }
                TextButton(onClick = model::resetTouchLayout) { Text("Reset") }
            }
            Row {
                TextButton(onClick = { model.endTouchEditing(false) }) { Text("Cancel") }
                Button(onClick = { model.endTouchEditing(true) }) { Text("Save") }
            }
        }
    }
}

@Composable private fun Computers(model: ViewerModel) {
    var editing by remember { mutableStateOf<SavedHost?>(null) }
    var forgetting by remember { mutableStateOf<SavedHost?>(null) }
    Row(Modifier.fillMaxWidth(), horizontalArrangement = Arrangement.SpaceBetween, verticalAlignment = Alignment.CenterVertically) {
        Text("Computers", style = MaterialTheme.typography.titleMedium)
        TextButton(onClick = model::scan, enabled = !model.scanning) { Text(if (model.scanning) "Scanning…" else "Scan LAN") }
    }
    if (model.savedHosts.isNotEmpty()) {
        Text("Saved", color = Muted, style = MaterialTheme.typography.labelLarge)
        model.savedHosts.forEach { host ->
            Surface(color = Panel, shape = MaterialTheme.shapes.medium) {
                Column(Modifier.fillMaxWidth().padding(12.dp)) {
                    Text(host.label, style = MaterialTheme.typography.titleSmall)
                    Text(host.route, color = Muted, style = MaterialTheme.typography.bodySmall)
                    Row {
                        TextButton(onClick = { model.connect(host) }) { Text("Connect") }
                        TextButton(onClick = { model.openPad(host) }) { Text("Trackpad") }
                        if (host.wakes) TextButton(onClick = { model.wakeHost(host) }) { Text("Wake") }
                        TextButton(onClick = { model.testNetwork(host) }) { Text("Test") }
                        TextButton(onClick = { editing = host }) { Text("Edit") }
                        TextButton(onClick = { forgetting = host }) { Text("Forget") }
                    }
                }
            }
        }
    }
    if (model.nearbyHosts.isNotEmpty()) {
        Text("On this network", color = Muted, style = MaterialTheme.typography.labelLarge)
        model.nearbyHosts.forEach { host ->
            Surface(color = Panel, shape = MaterialTheme.shapes.medium) {
                Column(Modifier.fillMaxWidth().padding(12.dp)) {
                    Text(host.label, style = MaterialTheme.typography.titleSmall)
                    Text(host.address, color = Muted, style = MaterialTheme.typography.bodySmall)
                    TextButton(onClick = { model.connect(host) }) { Text("Connect") }
                }
            }
        }
    }
    model.discoveryStatus?.let { Text(it, color = Muted, style = MaterialTheme.typography.bodySmall) }

    editing?.let { host ->
        var name by remember(host) { mutableStateOf(host.alias.orEmpty()) }
        var route by remember(host) { mutableStateOf(host.preferred.orEmpty()) }
        AlertDialog(onDismissRequest = { editing = null }, title = { Text("Edit saved computer") }, text = {
            Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
                OutlinedTextField(name, { name = it }, label = { Text("Nickname") }, singleLine = true)
                OutlinedTextField(route, { route = it }, label = { Text("Preferred address") },
                    placeholder = { Text(host.endpoint) }, singleLine = true)
            }
        }, confirmButton = {
            TextButton(onClick = { model.editHost(host, name, route); editing = null }) { Text("Save") }
        }, dismissButton = { TextButton(onClick = { editing = null }) { Text("Cancel") } })
    }
    forgetting?.let { host ->
        AlertDialog(onDismissRequest = { forgetting = null }, title = { Text("Forget ${host.label}?") },
            text = { Text("Pair again to reconnect. This does not change permissions on the host computer.") },
            confirmButton = {
                TextButton(onClick = { model.forgetHost(host); forgetting = null }) { Text("Forget") }
            }, dismissButton = { TextButton(onClick = { forgetting = null }) { Text("Cancel") } })
    }
}

/** The host's apps as banner tiles, the desktop first. Pictures come from the host. */
@Composable private fun AppLauncher(model: ViewerModel, close: () -> Unit) {
    LaunchedEffect(Unit) { model.refreshGame() }
    val game = model.hostGame
    var switching by remember { mutableStateOf<HostApp?>(null) }
    var editing by remember { mutableStateOf<HostApp?>(null) }
    // Starting another game while the host keeps one quits it: ask first.
    val choose = { app: HostApp? ->
        if (app != null && game != null && game.id != app.id) switching = app else { close(); model.launch(app) }
    }
    AlertDialog(onDismissRequest = close, title = { Text("Start on ${model.hostName.orEmpty()}") }, text = {
        Column(verticalArrangement = Arrangement.spacedBy(10.dp)) {
            if (game != null) Row(verticalAlignment = Alignment.CenterVertically) {
                Text(if (game.live) "${game.name} is running" else "${game.name} is kept running" +
                    (game.keepSeconds?.let { ": it quits in ${maxOf(1, (it + 59) / 60)} min unless resumed" } ?: ""),
                    Modifier.weight(1f), color = Muted, style = MaterialTheme.typography.bodySmall)
                TextButton(onClick = { model.quitGame() }) { Text("Quit ${game.name}") }
            }
            LazyVerticalGrid(GridCells.Adaptive(170.dp), Modifier.heightIn(max = 420.dp),
                horizontalArrangement = Arrangement.spacedBy(10.dp), verticalArrangement = Arrangement.spacedBy(10.dp)) {
                item { AppTile("Desktop", null, model.runningApp == null) { choose(null) } }
                items(model.apps, key = { it.id }) { app ->
                    AppTile(app.name, model.artwork[app.id], model.runningApp == app.id, app.id,
                        kept = game?.id == app.id && model.runningApp != app.id, settings = { editing = app }) { choose(app) }
                }
            }
        }
    }, confirmButton = { TextButton(onClick = close) { Text("Close") } })
    editing?.let { app -> GameSettingsDialog(model, app) { editing = null } }
    switching?.let { app ->
        AlertDialog(onDismissRequest = { switching = null }, title = { Text("Quit ${game?.name ?: "the game"} and start ${app.name}?") },
            text = { Text("The host runs one game at a time.") },
            confirmButton = { TextButton(onClick = { switching = null; close(); model.launch(app) }) { Text("Quit and start") } },
            dismissButton = { TextButton(onClick = { switching = null }) { Text("Cancel") } })
    }
}

@Composable private fun AppTile(name: String, picture: ImageBitmap?, running: Boolean, id: String = "desktop",
                                kept: Boolean = false, settings: (() -> Unit)? = null, open: () -> Unit) {
    val hue = (id.hashCode().toLong() and 0xffff).toFloat() / 0xffff * 360f
    val shape = RoundedCornerShape(8.dp)
    Box(Modifier.fillMaxWidth().aspectRatio(460f / 215f).clip(shape)
        .background(Brush.linearGradient(listOf(Color.hsv(hue, 0.55f, 0.42f), Color.hsv(hue, 0.6f, 0.2f))))
        .border(if (running) 3.dp else 0.dp, if (running) Amber else Color.Transparent, shape)
        .clickable(onClickLabel = "Start") { open() }
        .semantics { contentDescription = if (running) "$name, on screen" else if (kept) "$name, running, resume" else name }) {
        if (picture != null) Image(picture, contentDescription = null, Modifier.fillMaxSize(), contentScale = ContentScale.Crop)
        Box(Modifier.fillMaxSize().background(Brush.verticalGradient(0.45f to Color.Transparent, 1f to Color(0xC0000000))))
        if (kept) Text("Running", Modifier.align(Alignment.TopEnd).padding(6.dp)
            .background(Color(0xCC15803D), RoundedCornerShape(50)).padding(horizontal = 8.dp, vertical = 2.dp),
            color = Color.White, style = MaterialTheme.typography.labelSmall)
        if (settings != null) TextButton(onClick = settings, Modifier.align(Alignment.TopStart)
            .semantics { contentDescription = "Settings for $name" }) { Text("⚙", color = Color.White) }
        Text(name + if (running) "  ✓" else "", Modifier.align(Alignment.BottomStart).padding(8.dp), color = Color.White,
            maxLines = 2, overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.labelLarge)
    }
}

/** What this device remembers for one game (GAME-12) */
@Composable private fun GameSettingsDialog(model: ViewerModel, app: HostApp, close: () -> Unit) {
    var settings by remember { mutableStateOf(model.gameSettings[app.id] ?: GameSettings()) }
    AlertDialog(onDismissRequest = close, title = { Text(app.name) }, text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(4.dp)) {
            Choice("Picture", settings.mode, listOf(null) + VideoMode.entries.filter(model::offersVideo),
                { it?.label ?: "As for the desktop" }) { settings = settings.copy(mode = it) }
            Choice("Quality", settings.quality, listOf(null) + ViewerModel.Quality.entries,
                { it?.label ?: "As for the desktop" }) { settings = settings.copy(quality = it) }
            Choice("Video", settings.codec, listOf(null) + listOf(VideoCodec.AVC, VideoCodec.HEVC).filter(model::offersVideo),
                { it?.label ?: "As for the desktop" }) { settings = settings.copy(codec = it) }
            Choice("Controllers", settings.pads, PadLayout.entries, { it.label }) { settings = settings.copy(pads = it) }
            Text("The picture changes the next time the game starts. One the host keeps running stays as it is until it is quit.",
                color = Muted, style = MaterialTheme.typography.bodySmall)
        }
    }, confirmButton = { TextButton(onClick = { model.saveGameSettings(app, settings); close() }) { Text("Save") } },
        dismissButton = { TextButton(onClick = close) { Text("Cancel") } })
}

@Composable private fun <T> Choice(title: String, now: T, all: List<T>, label: (T) -> String, choose: (T) -> Unit) {
    var open by remember { mutableStateOf(false) }
    Row(verticalAlignment = Alignment.CenterVertically) {
        Text(title, Modifier.weight(0.4f))
        Box(Modifier.weight(0.6f)) {
            TextButton(onClick = { open = true }) { Text(label(now)) }
            DropdownMenu(expanded = open, onDismissRequest = { open = false }) {
                all.forEach { one -> DropdownMenuItem(text = { Text(label(one)) }, onClick = { open = false; choose(one) }) }
            }
        }
    }
}

/** Who is in the stream, and what this device can do there (DESK-6) */
@Composable private fun ViewersDialog(model: ViewerModel, room: ViewerRoom, close: () -> Unit) {
    AlertDialog(onDismissRequest = close, title = { Text("Viewers") }, text = {
        Column(Modifier.verticalScroll(rememberScrollState()), verticalArrangement = Arrangement.spacedBy(8.dp)) {
            room.asking.forEach { ask ->
                Text(if (ask.control) "${ask.name} asks for control" else "${ask.name} asks to watch")
                Row {
                    TextButton(onClick = { model.answerViewer(ask, true) }) { Text("Allow") }
                    TextButton(onClick = { model.answerViewer(ask, false) }) { Text("Refuse") }
                }
            }
            room.askingToPlay.forEach { viewer ->
                Text("${viewer.name} asks to play with a controller")
                Row {
                    TextButton(onClick = { model.letPlay(viewer, true) }) { Text("Allow") }
                    TextButton(onClick = { model.letPlay(viewer, false) }) { Text("Refuse") }
                }
            }
            room.viewers.forEach { viewer ->
                Row(verticalAlignment = Alignment.CenterVertically) {
                    Column(Modifier.weight(1f)) {
                        Text(viewer.name + if (viewer.you) " (you)" else "")
                        Text((if (viewer.control) "in control" else if (viewer.playing) "playing" else "watching") + if (viewer.recording) " · recording" else "",
                            color = Muted, style = MaterialTheme.typography.bodySmall)
                    }
                    if (room.inControl && !viewer.control && room.play != null) {
                        TextButton(onClick = { model.letPlay(viewer, !viewer.playing) }) { Text(if (viewer.playing) "Stop playing" else "Let play") }
                    }
                    if (room.inControl && !viewer.control) TextButton(onClick = { model.giveControl(viewer) }) { Text("Give control") }
                }
            }
            if (!room.inControl) {
                if (room.waiting) Text("You asked for control: waiting for an answer.", color = Muted)
                else Button(onClick = model::askControl) { Text("Ask for control") }
                room.play?.let { play ->
                    val you = room.viewers.firstOrNull { it.you }
                    when {
                        play.you -> {
                            Text("Your controllers play in the stream.", color = Muted)
                            if (you != null) Button(onClick = { model.letPlay(you, false) }) { Text("Stop playing") }
                        }
                        play.waiting -> Text("You asked to play: waiting for an answer.", color = Muted)
                        play.allowed -> Button(onClick = model::askToPlay) { Text("Ask to play") }
                        else -> Text("To play along, allow Controllers for this device on the host's page.", color = Muted)
                    }
                }
            } else if (room.viewers.size < 2) {
                Text("Nobody else is watching. Others who ask show up here.", color = Muted)
            }
            model.roomMessage?.let { Text(it, color = MaterialTheme.colorScheme.error) }
        }
    }, confirmButton = { TextButton(onClick = close) { Text("Done") } })
}

@Composable private fun SessionStrip(model: ViewerModel, viewport: RemoteViewport?, report: () -> Unit,
                                     fullscreen: Boolean, toggleFullscreen: () -> Unit) {
    val info = model.stream
    var clipboard by remember(info?.generation) { mutableStateOf(false) }
    var files by remember { mutableStateOf(false) }
    var chat by remember(info?.generation) { mutableStateOf(false) }
    var options by remember { mutableStateOf(false) }
    var help by remember { mutableStateOf(false) }
    var launcher by remember { mutableStateOf(false) }
    var viewers by remember { mutableStateOf(false) }
    if (launcher) AppLauncher(model) { launcher = false }
    val room = model.room
    if (viewers && room != null) ViewersDialog(model, room) { viewers = false }
    // Someone asks the viewer in control: answer without opening the list.
    val ask = room?.takeIf { it.inControl }?.asking?.firstOrNull()
    if (ask != null && !viewers) AlertDialog(onDismissRequest = {},
        title = { Text(if (ask.control) "${ask.name} asks for control" else "${ask.name} asks to watch") },
        text = { Text(if (ask.control) "They'd use the keyboard and mouse, and you'd watch." else "They'd see this desktop, and hear it if allowed.") },
        confirmButton = { TextButton(onClick = { model.answerViewer(ask, true) }) { Text("Allow") } },
        dismissButton = { TextButton(onClick = { model.answerViewer(ask, false) }) { Text("Refuse") } })
    val player = room?.askingToPlay?.firstOrNull()
    if (player != null && ask == null && !viewers) AlertDialog(onDismissRequest = {},
        title = { Text("${player.name} asks to play") },
        text = { Text("Their controllers would play in this game beside yours. They'd get no keyboard or mouse.") },
        confirmButton = { TextButton(onClick = { model.letPlay(player, true) }) { Text("Allow") } },
        dismissButton = { TextButton(onClick = { model.letPlay(player, false) }) { Text("Refuse") } })
    HorizontalDivider(color = Rule)
    Surface(color = Chrome) {
        Column {
        Row(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 7.dp),
            verticalAlignment = Alignment.CenterVertically, horizontalArrangement = Arrangement.SpaceBetween) {
            Column(Modifier.weight(1f)) {
                Text(if (model.controlling) "Controlling" else if (model.playsAlong) "Playing" else "View only",
                    color = Amber, style = MaterialTheme.typography.labelLarge)
                Text(model.hostName.orEmpty(), maxLines = 1, overflow = TextOverflow.Ellipsis,
                    color = Muted, style = MaterialTheme.typography.labelMedium)
            }
            if (info?.audio == true) {
                TextButton(onClick = model::toggleMute) { Text(if (model.muted) "Sound on" else "Mute") }
            }
            if (model.apps.isNotEmpty()) {
                TextButton(onClick = { model.pauseControl(); launcher = true }) { Text("Apps") }
            }
            if (model.microphoneOn || (model.microphoneOffered && model.canControl)) MicrophoneButton(model)
            TextButton(onClick = { model.pauseControl(); model.toggleRecording() }) {
                Text(if (model.recording == null) "Record" else "Stop ●", color = if (model.recording == null) Color.Unspecified else RecordRed)
            }
            if (room != null) {
                TextButton(onClick = { model.pauseControl(); viewers = true }) {
                    Text(if (room.viewers.size > 1) "Viewers · ${room.viewers.size}" else "Viewers")
                }
            }
            Box {
                TextButton(onClick = { model.pauseControl(); options = true }) { Text("Picture") }
                DropdownMenu(expanded = options, onDismissRequest = { options = false }) {
                    DropdownMenuItem(text = { Text("Fit to screen") },
                        onClick = { options = false; model.chooseActualPixels(false) })
                    DropdownMenuItem(text = { Text("Actual pixels") },
                        onClick = { options = false; model.chooseActualPixels(true) })
                    DropdownMenuItem(text = { Text(if (fullscreen) "Exit full screen" else "Full screen") },
                        onClick = { options = false; toggleFullscreen() })
                    if (model.displays.size > 1) {
                        model.displays.forEach { display ->
                            DropdownMenuItem(
                                text = {
                                    Column {
                                        Text(display.label + if (model.selectedDisplay == display) " (selected)" else "")
                                        if (display.detail.isNotEmpty()) Text(display.detail, color = Muted,
                                            style = MaterialTheme.typography.labelSmall)
                                    }
                                },
                                onClick = { options = false; model.selectDisplay(display) },
                            )
                        }
                        HorizontalDivider(color = Rule)
                    }
                    DropdownMenuItem(text = { Text("Refresh picture") }, onClick = { options = false; model.refreshPicture() })
                    DropdownMenuItem(text = { Text(if (model.showHealth) "Hide statistics" else "Statistics") },
                        onClick = { options = false; model.showHealth = !model.showHealth })
                    DropdownMenuItem(text = { Text("Preview diagnostic report") }, onClick = { options = false; report() })
                    ViewerModel.Quality.entries.forEach { preset ->
                        DropdownMenuItem(
                            text = { Text(preset.label + if (model.quality == preset) " (selected)" else "") },
                            onClick = { options = false; model.chooseQuality(preset) },
                        )
                    }
                    if (model.canTouchPlay) {
                        HorizontalDivider(color = Rule)
                        DropdownMenuItem(text = { Text("On-screen controller" + if (model.touchControls) " (on)" else "") },
                            onClick = { options = false; model.chooseTouchControls(!model.touchControls) })
                        DropdownMenuItem(text = { Text("Change the on-screen controller…") }, onClick = { options = false; model.editTouch() })
                    }
                    HorizontalDivider(color = Rule)
                    listOf(false to "Lowest latency", true to "Smoothest").forEach { (smooth, label) ->
                        DropdownMenuItem(text = { Text(label + if (model.smooth == smooth) " (selected)" else "") },
                            onClick = { options = false; model.chooseSmooth(smooth) })
                    }
                    if (model.canChooseSmooth) {
                        HorizontalDivider(color = Rule)
                        VideoMode.entries.forEach { mode ->
                            DropdownMenuItem(text = { Text(mode.label +
                                if (model.videoMode != mode || model.videoNotice != null) " (restart)" else " (selected)") },
                                onClick = { options = false; model.chooseVideoMode(mode) })
                        }
                    }
                    if (model.canChooseOwnMonitor && model.runningApp == null) {
                        HorizontalDivider(color = Rule)
                        DropdownMenuItem(
                            text = { Text(if (model.ownMonitor) "Show the host's screens (restart)"
                                else "Give the desktop a screen of its own (restart)") },
                            onClick = { options = false; model.chooseOwnMonitor(!model.ownMonitor) },
                        )
                    }
                    if (model.canChoosePrivacy && model.runningApp == null) {
                        HorizontalDivider(color = Rule)
                        PrivacyScreen.entries.forEach { mode ->
                            DropdownMenuItem(text = { Text(mode.label + if (model.privacy == mode) " (selected)" else " (restart)") },
                                onClick = { options = false; model.choosePrivacy(mode) })
                        }
                    }
                    if (model.canChooseHevc && model.canChooseAvc) {
                        HorizontalDivider(color = Rule)
                        listOf(false to "H.264 compatibility", true to "Prefer HEVC").forEach { (hevc, label) ->
                            DropdownMenuItem(text = { Text(label +
                                if (model.preferred != (if (hevc) VideoCodec.HEVC else VideoCodec.AVC) || model.videoNotice != null) " (restart)"
                                else " (selected)") },
                                onClick = { options = false; model.chooseVideo(model.videoMode, hevc) })
                        }
                    }
                    if (model.canChooseSharp) {
                        // Full colour detail for text, from the host's CPU (DESK-5).
                        val sharp = model.preferred == VideoCodec.SHARP
                        HorizontalDivider(color = Rule)
                        DropdownMenuItem(
                            text = { Text(if (sharp) "Standard video (restart)" else "Sharp text (restart)") },
                            onClick = { options = false; model.chooseVideo(model.videoMode, if (sharp) VideoCodec.AVC else VideoCodec.SHARP) },
                        )
                    }
                }
            }
        }
        Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
            Text(info?.label.orEmpty(), maxLines = 2, overflow = TextOverflow.Ellipsis,
                color = Muted, style = MaterialTheme.typography.labelMedium)
            model.lockMessage?.let { Text(it, style = MaterialTheme.typography.bodyMedium) }
            model.videoNotice?.let { Text(it, maxLines = 2, overflow = TextOverflow.Ellipsis,
                color = Muted, style = MaterialTheme.typography.labelSmall) }
            Text(when {
                info?.audio != true -> "Audio unavailable"
                model.muted -> "Muted"
                model.audioIssue != null -> model.audioIssue.orEmpty()
                model.audioMetrics?.samples == 0L || model.audioMetrics == null -> "Waiting for audio"
                model.audioMetrics?.silent == true -> "Host audio is silent"
                else -> "Host audio playing"
            }, maxLines = 2, overflow = TextOverflow.Ellipsis, color = Muted, style = MaterialTheme.typography.labelSmall)
        }
        Row(Modifier.horizontalScroll(rememberScrollState()).padding(horizontal = 8.dp),
            verticalAlignment = Alignment.CenterVertically) {
            if (model.canChat) {
                TextButton(onClick = { model.pauseControl(); chat = true }) { Text("Chat") }
            }
            if (model.canReadClipboard || model.canWriteClipboard) {
                TextButton(onClick = { model.pauseControl(); clipboard = !clipboard }) {
                    Text(if (clipboard) "Hide clipboard" else "Clipboard")
                }
            }
            if (model.files.canSend || model.files.canReceive || model.files.shown != null) {
                TextButton(onClick = { model.pauseControl(); files = !files }) { Text(if (files) "Hide files" else "Files") }
            }
            if (model.canControl) {
                TextButton(onClick = {
                    if (model.controlling) model.pauseControl()
                    else if (viewport?.hasWindowFocus() == true) model.takeControl()
                }, enabled = model.controlling || model.metrics.presented > 0) {
                    Text(if (model.controlling) "Pause control" else "Take control")
                }
                if (model.canTouch) TextButton(onClick = { model.chooseDirectTouch(!model.directTouch) }) {
                    Text(if (model.directTouch) "Direct touch" else "Trackpad")
                }
                if (model.controlling) {
                    TextButton(onClick = { viewport?.showKeyboard() }) { Text("Keyboard") }
                    for ((label, spoken, code) in listOf(Triple("Esc", "Escape", RemoteKeys.ESC),
                        Triple("Tab", "Tab", RemoteKeys.TAB), Triple("↑", "Up arrow", 103), Triple("↓", "Down arrow", 108),
                        Triple("←", "Left arrow", 105), Triple("→", "Right arrow", 106))) {
                        TextButton(modifier = Modifier.semantics { contentDescription = spoken },
                            onClick = { viewport?.shortcut(code) }) { Text(label, Modifier.clearAndSetSemantics {}) }
                    }
                    for ((label, code) in listOf("Ctrl" to RemoteKeys.CTRL, "Alt" to RemoteKeys.ALT,
                        "Shift" to RemoteKeys.SHIFT, "Meta" to RemoteKeys.META)) {
                        FilterChip(modifier = Modifier.padding(horizontal = 3.dp),
                            selected = viewport?.nextModifiers?.contains(code) == true,
                            onClick = { viewport?.toggleModifier(code) }, label = { Text(label) })
                    }
                }
            } else Text("Host has not granted control", color = Muted, style = MaterialTheme.typography.labelMedium)
            TextButton(onClick = { model.pauseControl(); help = true }) { Text("Gestures") }
        }
        if (clipboard) Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp)) {
            if (model.canWriteClipboard) TextButton(onClick = { model.exchangeClipboard(true) },
                enabled = !model.clipboardBusy) { Text("Send tablet clipboard") }
            if (model.canReadClipboard) TextButton(onClick = { model.exchangeClipboard(false) },
                enabled = !model.clipboardBusy) { Text("Copy host clipboard") }
            model.clipboardStatus?.let { Text(it, color = Muted, style = MaterialTheme.typography.labelSmall) }
        }
        if (files) FilesPanel(model.files)
        }
    }
    if (chat && model.canChat && info != null) {
        SessionChatDialog(model, info.generation) { chat = false }
    }
    if (help) AlertDialog(onDismissRequest = { help = false }, title = { Text("Viewer gestures") },
        text = { Text("Slide to move the pointer. Tap to click, tap with two fingers to right-click, hold to drag, and slide with two fingers to scroll. Pinch to zoom. In view-only, drag to pan a zoomed picture. Direct touch is available only when the host supports it.") },
        confirmButton = { TextButton(onClick = { help = false }) { Text("Done") } })
}

/** Files each way (DESK-4): the system's pickers choose what to send and where to save. */
@Composable private fun FilesPanel(files: ViewerFiles) {
    val pick = rememberLauncherForActivityResult(ActivityResultContracts.OpenDocument()) { uri -> uri?.let { files.send(it) } }
    val save = rememberLauncherForActivityResult(ActivityResultContracts.CreateDocument("application/octet-stream")) { uri ->
        uri?.let { files.receive(it) }
    }
    Column(Modifier.fillMaxWidth().padding(horizontal = 16.dp, vertical = 4.dp)) {
        Row(verticalAlignment = Alignment.CenterVertically) {
            if (files.canSend) TextButton(onClick = { pick.launch(arrayOf("*/*")) }, enabled = !files.busy) { Text("Send a file") }
            if (files.canReceive) TextButton(onClick = files::checkOffer, enabled = !files.checking) { Text("Check for the host's file") }
        }
        files.offer?.takeIf { !it.folder }?.let { offer ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Text("${offer.name}, ${byteText(offer.size)}", Modifier.weight(1f, fill = false), maxLines = 1,
                    overflow = TextOverflow.Ellipsis, style = MaterialTheme.typography.bodySmall)
                TextButton(onClick = { save.launch(offer.name) }, enabled = !files.busy) { Text("Save it") }
            }
        }
        files.shown?.let { shown ->
            Row(verticalAlignment = Alignment.CenterVertically) {
                Column(Modifier.weight(1f)) {
                    Text(when {
                        shown.paused -> "${shown.name} is paused: the connection dropped. It goes on when the viewer reconnects."
                        shown.waiting -> "Waiting for the host to accept ${shown.name}…"
                        else -> "${if (shown.sending) "Sending" else "Receiving"} ${shown.name}: ${byteText(shown.done)} of ${byteText(shown.total)}"
                    }, style = MaterialTheme.typography.bodySmall)
                    if (!shown.paused && !shown.waiting && shown.total > 0)
                        LinearProgressIndicator(progress = { shown.done.toFloat() / shown.total }, modifier = Modifier.fillMaxWidth())
                }
                TextButton(onClick = files::cancel) { Text("Cancel") }
            }
        }
        files.message?.let { Text(it, color = Muted, style = MaterialTheme.typography.labelSmall) }
        if (files.canSend) Text("Or drop a file on the stream from another app.", color = Muted, style = MaterialTheme.typography.labelSmall)
    }
}

private fun byteText(bytes: Long): String = when {
    bytes >= 1L shl 30 -> "%.1f GB".format(bytes / (1L shl 30).toDouble())
    bytes >= 1L shl 20 -> "%.1f MB".format(bytes / (1L shl 20).toDouble())
    bytes >= 1024 -> "${bytes / 1024} KB"
    else -> "$bytes bytes"
}

@Composable
private fun BringUp() {
    var facts by remember { mutableStateOf<List<Pair<String, String>>?>(null) }
    LaunchedEffect(Unit) { facts = withContext(Dispatchers.IO) { DeviceFacts.read() } }
    Text("Device readiness", style = MaterialTheme.typography.headlineSmall)
    Surface(color = Panel, shape = MaterialTheme.shapes.medium) {
        Column(Modifier.fillMaxWidth().padding(16.dp), verticalArrangement = Arrangement.spacedBy(14.dp)) {
            facts?.forEach { (label, value) ->
                Column(verticalArrangement = Arrangement.spacedBy(2.dp)) {
                    Text(label, color = Muted, style = MaterialTheme.typography.labelMedium)
                    Text(value, style = MaterialTheme.typography.bodyMedium, fontFamily = FontFamily.Monospace)
                }
            } ?: Text("Checking native library and hardware decoders…")
        }
    }
}

internal object DeviceFacts {
    fun read(): List<Pair<String, String>> = listOf(
        "Device" to "${Build.MANUFACTURER} ${Build.MODEL}",
        "Android" to "${Build.VERSION.RELEASE}  ·  API ${Build.VERSION.SDK_INT}",
        "ABI" to Build.SUPPORTED_ABIS.joinToString(),
        "Rust bridge" to runCatching { "JNI ABI ${RustBindings.abiVersion()}" }.getOrElse { "Could not load native library" },
        "Hardware H.264" to hardwareDecoder("video/avc"),
        "Hardware HEVC" to hardwareDecoder("video/hevc"),
    )

    private fun hardwareDecoder(mime: String): String = runCatching {
        MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.asSequence()
            .filter { !it.isEncoder && it.isHardwareAccelerated && !it.isAlias && it.supportedTypes.contains(mime) }
            .map { it.name }.distinct().joinToString().ifEmpty { "Not advertised" }
    }.getOrElse { "Could not query" }
}

/** Asks Android for the microphone the first time, then turns it on for the PC, or off (GAME-10). */
@Composable
private fun MicrophoneButton(model: ViewerModel) {
    val context = LocalContext.current
    val ask = rememberLauncherForActivityResult(ActivityResultContracts.RequestPermission()) { allowed ->
        if (allowed) model.toggleMicrophone() else model.microphoneRefused()
    }
    TextButton(onClick = {
        val allowed = context.checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED
        if (model.microphoneOn || allowed) model.toggleMicrophone() else ask.launch(Manifest.permission.RECORD_AUDIO)
    }) {
        Text(if (model.microphoneOn) "Mic off ●" else "Mic", color = if (model.microphoneOn) RecordRed else Color.Unspecified)
    }
}
