package net.trillia.stellar.desktop

import kotlinx.serialization.Serializable
import net.trillia.stellar.EntityId
import net.trillia.stellar.EntityKind

@Serializable
object EmptyRoute : Route

@Serializable
object SchemaRoute : Route

@Serializable
object ImportRoute : Route

@Serializable
object SessionsRoute : Route

@Serializable
data class EntityTableRoute(
    val entityKind: EntityKind,
) : Route

@Serializable
data class EntityRoute(
    val entityId: EntityId,
) : Route

interface Route
