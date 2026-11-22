package net.trillia.stellar.desktop

import androidx.compose.foundation.gestures.scrollable
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.wrapContentHeight
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.mutableStateSetOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.unit.dp
import net.trillia.stellar.EntityId
import net.trillia.stellar.SchemaManager
import net.trillia.stellar.desktop.table.TableLayout
import uniffi.stellar.Core
import uniffi.stellar_graph.RelationJoinDirection
import uniffi.stellar_graph.SlotValue
import uniffi.stellar_graph.TableQueryRows

@Composable
fun EntityPage(
    core: Core,
    schemaManager: SchemaManager,
    selectedEntity: EntityId,
    onNavigate: (Route) -> Unit,
) {
    val schemaNullable by schemaManager.schemaState.collectAsState()
    val schema = schemaNullable ?: return

    val entityKind = selectedEntity.entityKind()
    val entitySchema = schema.graph.entities[entityKind] ?: error("missing entity schema for selected entity kind")

    val entityQuery =
        rememberEntityTableState(
            core,
            schema,
            rows =
                TableQueryRows.Entity(selectedEntity),
        )

    Column(
        Modifier.verticalScroll(rememberScrollState()).padding(8.dp),
        verticalArrangement = Arrangement.spacedBy(8.dp),
    ) {
        Text("entity id: $selectedEntity")

        Text("schema: $entitySchema")

        entitySchema.attributes.forEach { (attributeKind, attributeSchema) ->
            val attributeOutputIndex =
                entityQuery.query.attributes
                    .getValue(attributeKind)
                    .toInt()
            EntityInspectorField(
                fieldKey = selectedEntity to attributeKind,
                attributeSchema = attributeSchema,
                values =
                    entityQuery.data.value.map {
                        (it.getOrNull(attributeOutputIndex) as? SlotValue.SvValue)?.v1
                    },
                onSet = { value ->
//                    onSetEntityAttribute(it, attributeKind, value)
                },
            )
        }

        RelationDirection.entries.forEach { direction ->
            val visibleRelations =
                schema.graph.relations.mapNotNull { (relationKind, relationSchema) ->
                    val (selfKind, otherKind) =
                        when (direction) {
                            RelationDirection.OUTGOING -> relationSchema.source to relationSchema.target
                            RelationDirection.INCOMING -> relationSchema.target to relationSchema.source
                        }
                    if (selfKind != entityKind) return@mapNotNull null
                    val otherSchema = schema.graph.entities[otherKind] ?: return@mapNotNull null
                    (relationKind to relationSchema) to (otherKind to otherSchema)
                }

            visibleRelations.forEach { (relationKindAndSchema, otherKindAndSchema) ->
                val (relationKind, relationSchema) = relationKindAndSchema
                val (otherKind, otherSchema) = otherKindAndSchema

                Text("${otherSchema.name}")

                val state =
                    rememberEntityTableState(
                        core,
                        schema,
                        rows =
                            TableQueryRows.Related(
                                entity = selectedEntity,
                                relation = relationKind,
                                direction =
                                    when (direction) {
                                        RelationDirection.OUTGOING -> RelationJoinDirection.OUTGOING
                                        RelationDirection.INCOMING -> RelationJoinDirection.INCOMING
                                    },
                                otherKind = otherKind,
                                relationId = null,
                                relationAttributes = emptyMap(),
                            ),
                    )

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
                                core.play(entityId)
                            },
                            onInspectEntity = { entityId ->
                                onNavigate(EntityRoute(entityId))
                            },
                            layout = TableLayout.Inline,
                        )
                    }

                    if (isSettingsVisible) {
                        EntityTableSettingsInspector(
                            entityTable = state,
                        )
                    } else if (selected.isNotEmpty()) {
                        EntityInspector(
                            schema = schema,
                            selectedEntity = otherKind,
                            entityTable = state,
                            selected = selected,
                            onSetEntityAttribute = core::setEntityAttribute,
                            onSetRelationAttribute = core::setRelationAttribute,
                        )
                    }
                }
            }
        }
    }
}
