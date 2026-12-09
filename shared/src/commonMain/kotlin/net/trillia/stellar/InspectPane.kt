package net.trillia.stellar

import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Row
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableStateSetOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import net.trillia.stellar.desktop.EntityInspector
import net.trillia.stellar.desktop.EntityRoute
import net.trillia.stellar.desktop.EntityTable
import net.trillia.stellar.desktop.EntityTableSettingsInspector
import net.trillia.stellar.desktop.Route
import net.trillia.stellar.desktop.rememberEntityTableState
import net.trillia.stellar.desktop.table.TableLayout
import uniffi.stellar.Core
import uniffi.stellar_graph.EntityKind
import uniffi.stellar_graph.TableQueryRows

@Composable
fun InspectPane(
    core: Core,
    schemaManager: SchemaManager,
    selectedEntity: EntityKind,
    onNavigate: (Route) -> Unit,
) {
    val schemaNullable by schemaManager.schemaState.collectAsState()
    val schema = schemaNullable ?: return

    val state = rememberEntityTableState(core, schema, rows = TableQueryRows.Kind(selectedEntity))

    val selected = remember(selectedEntity) { mutableStateSetOf<EntityId>() }

    var isSettingsVisible by remember { mutableStateOf(false) }

    Row {
        Box(Modifier.weight(1f)) {
            EntityTable(
                state = state,
                selected = selected,
                onSettingsClick = {
                    isSettingsVisible = !isSettingsVisible
                },
                onPlayEntity = { entityId ->
//                    core.play(entityId)
                    core.queueFront(entityId)
                },
                onInspectEntity = { entityId ->
                    onNavigate(EntityRoute(entityId))
                },
                layout = TableLayout.Full,
            )
        }

        if (isSettingsVisible) {
            EntityTableSettingsInspector(
                entityTable = state,
            )
        } else if (selected.isNotEmpty()) {
            EntityInspector(
                schema = schema,
                selectedEntity = selectedEntity,
                entityTable = state,
                selected = selected,
                onSetEntityAttribute = core::setEntityAttribute,
                onSetRelationAttribute = core::setRelationAttribute,
            )
        }
    }
}

// @Composable
// @Preview
// fun InspectPanePreview() {
//    Box(modifier = Modifier.padding(16.dp)) {
//        InspectPane()
//    }
// }
