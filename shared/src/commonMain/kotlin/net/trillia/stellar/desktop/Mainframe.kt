package net.trillia.stellar.desktop

import androidx.compose.foundation.background
import androidx.compose.foundation.border
import androidx.compose.foundation.gestures.awaitEachGesture
import androidx.compose.foundation.gestures.awaitFirstDown
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.fillMaxHeight
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.material3.AlertDialog
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateListOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.drawBehind
import androidx.compose.ui.geometry.Offset
import androidx.compose.ui.graphics.Brush
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.PointerEventType
import androidx.compose.ui.input.pointer.isBackPressed
import androidx.compose.ui.input.pointer.isForwardPressed
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.text.font.FontFamily
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.em
import androidx.compose.ui.unit.sp
import androidx.navigation3.runtime.NavEntry
import androidx.navigation3.ui.NavDisplay
import kotlinx.coroutines.delay
import kotlinx.coroutines.isActive
import kotlinx.coroutines.launch
import net.trillia.stellar.AppColors
import net.trillia.stellar.ConvertNotificationManager
import net.trillia.stellar.DevicesManager
import net.trillia.stellar.InspectPane
import net.trillia.stellar.PlayerManager
import net.trillia.stellar.SchemaManager
import net.trillia.stellar.mobile.SessionsScreen
import net.trillia.stellar.runIf
import org.jetbrains.compose.resources.Font
import stellar.shared.generated.resources.Res
import stellar.shared.generated.resources.tahoma
import uniffi.stellar.Core
import uniffi.stellar.logError

@Composable
fun Mainframe(
    core: Core,
    devicesManager: DevicesManager,
    schemaManager: SchemaManager,
    playerManager: PlayerManager,
    convertNotificationManager: ConvertNotificationManager,
) {
    val backStack = remember { mutableStateListOf<Route>(SessionsRoute) }
    val forwardStack = remember { mutableStateListOf<Route>() }

    val handleNavigate = fun(route: Route) {
        if (backStack.lastOrNull() == route) {
            return
        }

        backStack.add(route)
        forwardStack.clear()
    }

    val handleBack = fun() {
        if (backStack.size == 1) {
            return
        }

        val prev = backStack.removeLastOrNull()
        if (prev != null) {
            forwardStack.add(prev)
        }
    }

    val handleForward = fun() {
        if (forwardStack.isEmpty()) {
            return
        }

        val next = forwardStack.removeLastOrNull()
        if (next != null) {
            backStack.add(next)
        }
    }

    val currentRoute = backStack.lastOrNull() ?: EmptyRoute

    ConvertNotificationDialog(core, convertNotificationManager)

    Column(
        Modifier.pointerInput(Unit) {
            awaitEachGesture {
                while (true) {
                    val event = awaitPointerEvent()
                    if (event.type == PointerEventType.Press && event.buttons.isBackPressed) {
                        event.changes.forEach { it.consume() }
                        handleBack()
                    } else if (event.type == PointerEventType.Press && event.buttons.isForwardPressed) {
                        event.changes.forEach { it.consume() }
                        handleForward()
                    }
                }
            }
        },
    ) {
        Topbar(core = core, playerManager = playerManager)
        Row {
            Sidebar(schemaManager, currentRoute = currentRoute, onNavigate = handleNavigate)

            NavDisplay(
                backStack = backStack,
                onBack = handleBack,
                entryProvider = { key ->
                    when (key) {
                        is EntityTableRoute -> {
                            NavEntry(key) {
                                RouteWrapper {
                                    InspectPane(
                                        core = core,
                                        schemaManager = schemaManager,
                                        key.entityKind,
                                        onNavigate = handleNavigate,
                                    )
                                }
                            }
                        }

                        is EntityRoute -> {
                            NavEntry(key) {
                                RouteWrapper {
                                    EntityPage(
                                        core = core,
                                        schemaManager = schemaManager,
                                        key.entityId,
                                        onNavigate = handleNavigate,
                                    )
                                }
                            }
                        }

                        is ImportRoute -> {
                            NavEntry(key) {
                                RouteWrapper {
                                    Importer(core = core)
                                }
                            }
                        }

                        is SchemaRoute -> {
                            NavEntry(key) {
                                RouteWrapper {
                                    SchemaEditor(core, schemaManager)
                                }
                            }
                        }

                        is SessionsRoute -> {
                            NavEntry(key) {
                                RouteWrapper {
                                    SessionsScreen(
                                        core = core,
                                        devicesManager = devicesManager,
                                    )
                                }
                            }
                        }

                        else -> {
                            NavEntry(EmptyRoute) {
                                RouteWrapper {
                                    Text("Unknown route")
                                }
                            }
                        }
                    }
                },
            )
        }
    }
}

@Composable
private fun ConvertNotificationDialog(
    core: Core,
    convertNotificationManager: ConvertNotificationManager,
) {
    val coroutineScope = rememberCoroutineScope()

    val lastConvertNotification by convertNotificationManager.lastConvertNotificationState.collectAsState()
    var isVisible by
        remember(lastConvertNotification) {
            mutableStateOf(lastConvertNotification != null)
        }
    val hideConvertDialog = { isVisible = false }

    var isLoading by remember { mutableStateOf(false) }

    val convertNotification = lastConvertNotification
    if (isVisible && convertNotification != null) {
        AlertDialog(
            title = @Composable {
                Text("Convert library?")
            },
            confirmButton = @Composable {
                Button("Convert", onClick = {
                    if (isLoading) return@Button

                    coroutineScope.launch {
                        isLoading = true
                        try {
                            core.convertLibrary(convertNotification)
                            convertNotificationManager.clearLastConvertNotification()
                        } catch (e: Exception) {
                            logError("failed to convert library: $e")
                        } finally {
                            isLoading = false
                        }
                    }
                })
            },
            dismissButton = @Composable {
                Button("Dismiss", onClick = hideConvertDialog)
            },
            text = @Composable {
                Text("Connected to ${convertNotification.endpointId.toHexString().slice(0..6)}")
            },
            onDismissRequest = hideConvertDialog,
        )
    }
}

// Navigation can show multiple routes on screen at once, so we need to render the background in
// each one
@Composable
fun RouteWrapper(content: @Composable () -> Unit) {
    Box(Modifier.fillMaxSize().background(AppColors.Background)) {
        content()
    }
}

fun Modifier.bottomBorder(
    width: Dp = 1.dp,
    color: Color,
) = this.drawBehind {
    val strokePx = width.toPx()
    val y = size.height - strokePx / 2f
    drawLine(
        color = color,
        start = Offset(0f, y),
        end = Offset(size.width, y),
        strokeWidth = strokePx,
    )
}

fun Modifier.rightBorder(
    width: Dp = 1.dp,
    color: Color,
) = this.drawBehind {
    val strokePx = width.toPx()
    val x = size.width - strokePx / 2f
    drawLine(
        color = color,
        start = Offset(x, 0f),
        end = Offset(x, size.height),
        strokeWidth = strokePx,
    )
}

@Composable
fun Topbar(
    core: Core,
    playerManager: PlayerManager,
) {
    val state by playerManager.playerState.collectAsState()

    var progress by remember { mutableStateOf(0.0) }

    LaunchedEffect(true) {
        while (isActive) {
            progress = core.playerProgressSeconds()
            delay(100L)
        }
    }

    Row(
        Modifier
            .fillMaxWidth()
            .height(60.dp)
            .background(AppColors.PaneSurface)
            .bottomBorder(1.dp, AppColors.LightLine),
    ) {
        Button("prev", onClick = { core.skipPrevious() })
        Button("next", onClick = { core.skipNext() })
        Button("pause", onClick = { core.pause() })
        Button("resume", onClick = { core.unpause() })
        Text("  progress: ${formatDuration(progress)}")
//        Text("progress: $progress")
        Text("  state: $state")
    }
}

@Composable
fun Sidebar(
    schemaManager: SchemaManager,
    currentRoute: Route,
    onNavigate: (Route) -> Unit,
) {
    val schemaNullable by schemaManager.schemaState.collectAsState()

    val schema = schemaNullable ?: return

    Column(
        Modifier
            .fillMaxHeight()
            .width(180.dp)
            .background(AppColors.PaneSurface)
            .runIf(currentRoute is EntityTableRoute) { rightBorder(2.dp, AppColors.Primary) },
    ) {
        SidebarTitle("Entities")
        schema.graph.entities.forEach {
            SidebarItem(
                it.value.name,
                isSelected = currentRoute is EntityTableRoute && currentRoute.entityKind == it.key,
                onClick = { onNavigate(EntityTableRoute(it.key)) },
            )
        }
        SidebarTitle("More items")
        SidebarItem(
            "Import",
            isSelected = currentRoute is ImportRoute,
            onClick = { onNavigate(ImportRoute) },
        )
        SidebarItem(
            "Schema",
            isSelected = currentRoute is SchemaRoute,
            onClick = { onNavigate(SchemaRoute) },
        )
        SidebarItem(
            "Sessions",
            isSelected = currentRoute is SessionsRoute,
            onClick = { onNavigate(SessionsRoute) },
        )
    }
}

@Composable
fun SidebarTitle(label: String) {
    Text(
        label,
        fontSize = 15.sp,
        fontWeight = FontWeight.Bold,
        color = AppColors.TextSecondary,
        modifier = Modifier.padding(start = 4.dp),
    )
}

@Composable
fun SidebarItem(
    label: String,
    isSelected: Boolean,
    onClick: () -> Unit,
) {
    val tahoma = FontFamily(Font(Res.font.tahoma))
    val cBg = Color.Transparent
    val bg = AppColors.Primary

    Row(
        modifier =
            Modifier
                .fillMaxWidth()
                .pointerInput(Unit) {
                    awaitEachGesture {
                        awaitFirstDown(requireUnconsumed = false)
                        onClick()
                    }
                }.run({
                    if (isSelected) background(bg) else background(cBg)
                }),
        horizontalArrangement = Arrangement.Start,
    ) {
        Text(
            label,
            fontFamily = tahoma,
            fontSize = 14.sp,
            fontWeight = FontWeight.Medium,
            lineHeight = 1.em,
            modifier = Modifier.padding(vertical = 3.dp, horizontal = 7.dp),
        )
    }
}
