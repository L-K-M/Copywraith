package ch.lkmc.copywraith.share

import android.app.Activity
import android.content.ClipData
import android.content.ClipDescription
import android.content.ClipboardManager
import android.content.Context
import android.content.ComponentName
import android.content.ContentResolver
import android.content.Intent
import android.content.ServiceConnection
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.net.Uri
import android.os.Build
import android.os.IBinder
import android.provider.OpenableColumns
import android.webkit.MimeTypeMap
import android.webkit.WebView
import app.tauri.annotation.Command
import app.tauri.annotation.TauriPlugin
import app.tauri.plugin.Invoke
import app.tauri.plugin.JSObject
import app.tauri.plugin.Plugin
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.io.FileOutputStream
import java.util.UUID
import rikka.shizuku.Shizuku

class ShizukuStartArgs {
  var server_url_primary: String? = null
  var server_url_fallback: String? = null
  var api_key: String? = null
}

@TauriPlugin
class CopywraithSharePlugin(private val activity: Activity) : Plugin(activity) {
  private var shizukuService: IShizukuClipboardService? = null
  private var shizukuRequested = false
  private var shizukuState = "disabled"
  private var shizukuMessage = "Shizuku clipboard listener is disabled."
  private var shizukuBackendUid: Int? = null
  private var lastShizukuText: String? = null
  private var lastShizukuTextAt: Long = 0L
  private var pendingShizukuConfig = ShizukuStartArgs()

  private val shizukuCallback = object : IShizukuClipboardCallback.Stub() {
    override fun onClipboardText(text: String?) {
      if (text.isNullOrBlank()) return
      if (text == lastShizukuText) return
      lastShizukuText = text
      lastShizukuTextAt = System.currentTimeMillis()

      val items = JSONArray()
      items.put(textShareItem(text).put("source_app", "Android Shizuku clipboard"))
      if (!persistShareBatch(items, JSONArray())) return

      val payload = JSObject()
      payload.put("captured_at", lastShizukuTextAt)
      trigger("shizuku-clipboard-staged", payload)
    }

    override fun onStatus(state: String?, message: String?) {
      updateShizukuStatus(state ?: "unknown", message ?: "Shizuku listener status changed.")
    }
  }

  private val shizukuConnection = object : ServiceConnection {
    override fun onServiceConnected(name: ComponentName?, service: IBinder?) {
      shizukuService = IShizukuClipboardService.Stub.asInterface(service)
      val boundService = shizukuService
      if (boundService == null) {
        updateShizukuStatus("unavailable", "Shizuku service returned no binder.")
        return
      }
      try {
        boundService.start(
          shizukuCallback,
          activity.packageName,
          pendingShizukuConfig.server_url_primary.orEmpty(),
          pendingShizukuConfig.server_url_fallback.orEmpty(),
          pendingShizukuConfig.api_key.orEmpty()
        )
        updateStatusFromService(boundService.status())
      } catch (e: Exception) {
        updateShizukuStatus("error", "Failed to start Shizuku listener: ${e.message ?: e.javaClass.simpleName}")
      }
    }

    override fun onServiceDisconnected(name: ComponentName?) {
      shizukuService = null
      updateShizukuStatus("stopped", "Shizuku clipboard listener disconnected.")
    }
  }

  private val binderReceivedListener = Shizuku.OnBinderReceivedListener {
    if (shizukuRequested) {
      startShizukuListenerIfReady()
    } else {
      updateShizukuStatus("available", "Shizuku is available but listener is disabled.")
    }
  }

  private val binderDeadListener = Shizuku.OnBinderDeadListener {
    shizukuService = null
    shizukuBackendUid = null
    updateShizukuStatus("unavailable", "Shizuku is not running.")
  }

  private val permissionResultListener = Shizuku.OnRequestPermissionResultListener { requestCode, grantResult ->
    if (requestCode == SHIZUKU_PERMISSION_REQUEST_CODE) {
      if (grantResult == PackageManager.PERMISSION_GRANTED) {
        startShizukuListenerIfReady()
      } else {
        updateShizukuStatus("permission_denied", "Shizuku permission was denied.")
      }
    }
  }

  override fun load(webView: WebView) {
    SystemBars.install(activity)
    handleShareIntent(activity.intent)
    installShizukuCallbacks()
  }

  override fun onNewIntent(intent: Intent) {
    handleShareIntent(intent)
  }

  override fun onConfigurationChanged(newConfig: Configuration) {
    // A night mode switch arrives here without recreating or resuming the
    // activity (the manifest's configChanges includes uiMode), so the resume
    // hook in SystemBars does not see it. `activity` is the one the plugin was
    // constructed with and goes stale once MainActivity is recreated, so
    // reapply() targets the host activity that last resumed.
    SystemBars.reapply(activity)
  }

  @Command
  fun collectPendingShare(invoke: Invoke) {
    val staged = handleShareIntent(activity.intent)
    val result = JSObject()
    result.put("staged", staged)
    invoke.resolve(result)
  }

  @Command
  fun shizukuStatus(invoke: Invoke) {
    refreshPassiveShizukuStatus()
    invoke.resolve(shizukuStatusObject())
  }

  @Command
  fun startShizukuClipboardListener(invoke: Invoke) {
    pendingShizukuConfig = try {
      invoke.parseArgs(ShizukuStartArgs::class.java)
    } catch (_: Exception) {
      ShizukuStartArgs()
    }
    shizukuRequested = true
    val started = startShizukuListenerIfReady(requestPermission = true)
    val result = shizukuStatusObject()
    result.put("started", started)
    invoke.resolve(result)
  }

  @Command
  fun stopShizukuClipboardListener(invoke: Invoke) {
    shizukuRequested = false
    try {
      shizukuService?.stop()
    } catch (_: Exception) {
    }
    shizukuService = null
    unbindShizukuService(remove = true)
    updateShizukuStatus("disabled", "Shizuku clipboard listener is disabled.")
    invoke.resolve(shizukuStatusObject())
  }

  @Command
  fun readClipboardText(invoke: Invoke) {
    val result = JSObject()
    try {
      val manager = activity.getSystemService(Context.CLIPBOARD_SERVICE) as ClipboardManager
      val clip = if (manager.hasPrimaryClip()) manager.primaryClip else null
      val sensitive = clip?.let { isSensitiveClip(it) } ?: false
      result.put("sensitive", sensitive)
      if (sensitive || clip == null || clip.itemCount == 0) {
        result.put("text", "")
      } else {
        val item = clip.getItemAt(0)
        val text = item.text?.toString()
          ?: item.coerceToText(activity)?.toString()
          ?: ""
        result.put("text", text)
      }
    } catch (e: Exception) {
      result.put("sensitive", false)
      result.put("text", "")
      result.put("error", e.message ?: e.javaClass.simpleName)
    }
    invoke.resolve(result)
  }

  private fun isSensitiveClip(clip: ClipData): Boolean {
    val extras = clip.description.extras ?: return false
    val key = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
      ClipDescription.EXTRA_IS_SENSITIVE
    } else {
      "android.content.extra.IS_SENSITIVE"
    }
    return extras.getBoolean(key, false)
  }

  @Command
  fun openLicenses(invoke: Invoke) {
    activity.startActivity(Intent(activity, LicensesActivity::class.java))
    invoke.resolve()
  }

  @Command
  fun readShizukuClipboard(invoke: Invoke) {
    val text = try {
      shizukuService?.readCurrentText(activity.packageName).orEmpty()
    } catch (e: Exception) {
      updateShizukuStatus("error", "Failed to read Shizuku clipboard: ${e.message ?: e.javaClass.simpleName}")
      ""
    }

    val result = shizukuStatusObject()
    result.put("text", text)
    invoke.resolve(result)
  }

  private fun installShizukuCallbacks() {
    try {
      Shizuku.addBinderReceivedListenerSticky(binderReceivedListener)
      Shizuku.addBinderDeadListener(binderDeadListener)
      Shizuku.addRequestPermissionResultListener(permissionResultListener)
      refreshPassiveShizukuStatus()
    } catch (e: Throwable) {
      updateShizukuStatus("unavailable", "Shizuku is not available on this device.")
    }
  }

  private fun refreshPassiveShizukuStatus() {
    try {
      if (!Shizuku.pingBinder()) {
        updateShizukuStatus("unavailable", "Shizuku is not installed or not running.")
        return
      }
      if (Shizuku.isPreV11()) {
        updateShizukuStatus("unsupported", "Shizuku pre-v11 is not supported.")
        return
      }
      shizukuBackendUid = Shizuku.getUid()
      if (Shizuku.checkSelfPermission() == PackageManager.PERMISSION_GRANTED) {
        if (shizukuRequested && shizukuService != null) {
          updateShizukuStatus("listening", "Shizuku clipboard listener is running.")
        } else {
          updateShizukuStatus("available", "Shizuku permission granted; listener is disabled.")
        }
      } else {
        updateShizukuStatus("permission_required", "Grant Shizuku permission to enable the listener.")
      }
    } catch (e: Throwable) {
      updateShizukuStatus("unavailable", "Shizuku is not available: ${e.message ?: e.javaClass.simpleName}")
    }
  }

  private fun startShizukuListenerIfReady(requestPermission: Boolean = false): Boolean {
    return try {
      if (!Shizuku.pingBinder()) {
        updateShizukuStatus("unavailable", "Shizuku is not installed or not running.")
        return false
      }
      if (Shizuku.isPreV11()) {
        updateShizukuStatus("unsupported", "Shizuku pre-v11 is not supported.")
        return false
      }
      shizukuBackendUid = Shizuku.getUid()
      if (Shizuku.checkSelfPermission() != PackageManager.PERMISSION_GRANTED) {
        if (requestPermission && !Shizuku.shouldShowRequestPermissionRationale()) {
          Shizuku.requestPermission(SHIZUKU_PERMISSION_REQUEST_CODE)
          updateShizukuStatus("permission_requested", "Waiting for Shizuku permission.")
        } else {
          updateShizukuStatus("permission_required", "Grant Shizuku permission to enable the listener.")
        }
        return false
      }
      if (Shizuku.getVersion() < 10) {
        updateShizukuStatus("unsupported", "Shizuku user services require Shizuku v10 or newer.")
        return false
      }
      if (shizukuService != null) {
        updateShizukuStatus("listening", "Shizuku clipboard listener is already running.")
        return true
      }

      updateShizukuStatus("starting", "Starting Shizuku clipboard listener.")
      Shizuku.bindUserService(shizukuUserServiceArgs(), shizukuConnection)
      true
    } catch (e: Throwable) {
      updateShizukuStatus("unavailable", "Shizuku listener unavailable: ${e.message ?: e.javaClass.simpleName}")
      false
    }
  }

  private fun unbindShizukuService(remove: Boolean) {
    try {
      if (Shizuku.pingBinder() && Shizuku.getVersion() >= 10) {
        Shizuku.unbindUserService(shizukuUserServiceArgs(), shizukuConnection, remove)
      }
    } catch (_: Throwable) {
    }
  }

  private fun shizukuUserServiceArgs(): Shizuku.UserServiceArgs {
    return Shizuku.UserServiceArgs(ComponentName(activity.packageName, ShizukuClipboardService::class.java.name))
      .daemon(true)
      .processNameSuffix("shizuku-clipboard")
      .tag("copywraith-shizuku-clipboard")
      .debuggable((activity.applicationInfo.flags and android.content.pm.ApplicationInfo.FLAG_DEBUGGABLE) != 0)
      .version(SHIZUKU_USER_SERVICE_VERSION)
  }

  /**
   * Reflect the helper's own report after start instead of always claiming it
   * is listening. A failed bind or a denied clipboard read sets an error or
   * unavailable status in the service, which used to be overwritten.
   */
  private fun updateStatusFromService(reported: String) {
    val separator = reported.indexOf(": ")
    val state = if (separator > 0) reported.substring(0, separator) else ""
    val message = if (separator > 0) reported.substring(separator + 2) else reported
    when (state) {
      "error", "unavailable" -> updateShizukuStatus(state, message)
      else -> updateShizukuStatus("listening", "Shizuku clipboard listener is running.")
    }
  }

  private fun updateShizukuStatus(state: String, message: String) {
    shizukuState = state
    shizukuMessage = message
    val payload = shizukuStatusObject()
    trigger("shizuku-status", payload)
  }

  private fun shizukuStatusObject(): JSObject {
    val result = JSObject()
    result.put("state", shizukuState)
    result.put("message", shizukuMessage)
    result.put("available", shizukuState != "unavailable")
    result.put("enabled", shizukuRequested)
    result.put("listening", shizukuState == "listening")
    result.put("backend_uid", shizukuBackendUid ?: JSONObject.NULL)
    result.put("last_clipboard_text_at", if (lastShizukuTextAt > 0) lastShizukuTextAt else JSONObject.NULL)
    return result
  }

  private fun handleShareIntent(intent: Intent?): Boolean {
    if (intent == null) return false
    val action = intent.action ?: return false
    if (action != Intent.ACTION_SEND && action != Intent.ACTION_SEND_MULTIPLE) return false

    val staged = when (action) {
      Intent.ACTION_SEND -> handleSendIntent(intent)
      Intent.ACTION_SEND_MULTIPLE -> handleSendMultipleIntent(intent)
      else -> false
    }

    // A share intent is one-shot. Consume it even when nothing could be staged
    // (an oversized file, an unreadable URI) so every refresh does not copy a
    // large video again. A rejected file is already recorded in the batch.
    intent.action = Intent.ACTION_MAIN
    intent.removeExtra(Intent.EXTRA_TEXT)
    intent.removeExtra(Intent.EXTRA_STREAM)

    return staged
  }

  private fun handleSendIntent(intent: Intent): Boolean {
    val items = JSONArray()
    val rejected = JSONArray()

    intent.getStringExtra(Intent.EXTRA_TEXT)
      ?.takeIf { it.isNotBlank() }
      ?.let { text -> items.put(textShareItem(text)) }

    intent.getParcelableExtra<Uri>(Intent.EXTRA_STREAM)
      ?.let { uri ->
        val outcome = persistSharedUri(uri, intent.type)
        outcome.item?.let(items::put)
        outcome.rejected?.let(rejected::put)
      }

    return persistShareBatch(items, rejected)
  }

  private fun handleSendMultipleIntent(intent: Intent): Boolean {
    val items = JSONArray()
    val rejected = JSONArray()
    val uris = intent.getParcelableArrayListExtra<Uri>(Intent.EXTRA_STREAM) ?: return false
    for (uri in uris) {
      val outcome = persistSharedUri(uri, intent.type)
      outcome.item?.let(items::put)
      outcome.rejected?.let(rejected::put)
    }

    return persistShareBatch(items, rejected)
  }

  private fun textShareItem(text: String): JSONObject {
    return JSONObject()
      .put("type", "text")
      .put("text", text)
  }

  private data class SharedUriOutcome(val item: JSONObject?, val rejected: JSONObject?)

  private fun persistSharedUri(uri: Uri, fallbackMimeType: String?): SharedUriOutcome {
    if (!isForeignContentUri(uri)) {
      // Scheme and authority only: the path can name the sender's files.
      android.util.Log.w(
        "CopywraithShare",
        "Ignoring shared URI (scheme=${uri.scheme}, authority=${uri.authority})"
      )
      // An untrusted URI is not a user-facing failure; leave it out of the
      // skipped list so a hostile share cannot inject text into the modal.
      return SharedUriOutcome(null, null)
    }

    val resolver = activity.contentResolver
    val mimeType = resolver.getType(uri) ?: fallbackMimeType ?: "application/octet-stream"
    val displayName = getDisplayName(uri) ?: fallbackFileName(mimeType)

    // Check the provider's declared size before reading. Without this an
    // oversized video was copied up to 64 MiB and then discarded.
    val declaredSize = getDeclaredSize(uri)
    if (declaredSize != null && declaredSize > MAX_SHARED_FILE_BYTES) {
      return SharedUriOutcome(null, rejectedShareItem(displayName, REJECT_TOO_LARGE))
    }

    val targetDir = File(activity.dataDir, "pending-shares/files").apply { mkdirs() }
    val target = File(
      targetDir,
      "${System.currentTimeMillis()}-${UUID.randomUUID()}-${safeFileName(displayName)}"
    )

    return try {
      val input = resolver.openInputStream(uri)
        ?: return SharedUriOutcome(null, rejectedShareItem(displayName, REJECT_UNREADABLE))
      input.use { stream ->
        FileOutputStream(target).use { output ->
          if (!copyWithLimit(stream, output, MAX_SHARED_FILE_BYTES)) {
            target.delete()
            return SharedUriOutcome(null, rejectedShareItem(displayName, REJECT_TOO_LARGE))
          }
        }
      }

      SharedUriOutcome(
        JSONObject()
          .put("type", "file")
          .put("mime_type", mimeType)
          .put("file_name", displayName)
          .put("stored_path", target.absolutePath),
        null
      )
    } catch (_: Exception) {
      target.delete()
      SharedUriOutcome(null, rejectedShareItem(displayName, REJECT_UNREADABLE))
    }
  }

  private fun rejectedShareItem(fileName: String, reason: String): JSONObject {
    return JSONObject()
      .put("file_name", fileName)
      .put("reason", reason)
  }

  private fun getDeclaredSize(uri: Uri): Long? {
    return try {
      activity.contentResolver.query(uri, arrayOf(OpenableColumns.SIZE), null, null, null)
        ?.use { cursor ->
          val index = cursor.getColumnIndex(OpenableColumns.SIZE)
          if (index >= 0 && cursor.moveToFirst() && !cursor.isNull(index)) {
            cursor.getLong(index)
          } else {
            null
          }
        }
    } catch (_: Exception) {
      null
    }
  }

  private fun persistShareBatch(items: JSONArray, rejected: JSONArray): Boolean {
    if (items.length() == 0 && rejected.length() == 0) return false

    val pendingDir = File(activity.dataDir, "pending-shares").apply { mkdirs() }
    val batch = JSONObject()
      .put("items", items)
      .put("rejected", rejected)
      .put("created_at", System.currentTimeMillis())
    val name = "${System.currentTimeMillis()}-${UUID.randomUUID()}.json"
    val target = File(pendingDir, name)
    val temporary = File(pendingDir, ".$name.tmp")

    return try {
      temporary.writeText(batch.toString())
      if (temporary.renameTo(target)) {
        true
      } else {
        temporary.delete()
        false
      }
    } catch (_: Exception) {
      temporary.delete()
      false
    }
  }

  /**
   * Accept only content:// URIs served by another app.
   *
   * The URI is opened with Copywraith's own permissions. A file:// URI (or one
   * from a provider in this package) would let any app that sends a share
   * intent make Copywraith import its private files, such as the database that
   * holds the server password, into history and sync them to every device.
   * Apps have shared through content:// URIs since Android 7.
   */
  private fun isForeignContentUri(uri: Uri): Boolean {
    if (uri.scheme != ContentResolver.SCHEME_CONTENT) return false
    val authority = uri.authority ?: return false
    val ownAuthorities = ownProviderAuthorities ?: return false
    return authority != activity.packageName &&
      !authority.startsWith("${activity.packageName}.") &&
      authority !in ownAuthorities
  }

  /**
   * Every authority declared by a provider in this package, including library
   * providers merged into the manifest whose authority need not start with the
   * package name. Null means the lookup failed; isForeignContentUri then
   * rejects every URI rather than trusting the prefix checks alone.
   */
  private val ownProviderAuthorities: Set<String>? by lazy {
    runCatching {
      @Suppress("DEPRECATION")
      activity.packageManager
        .getPackageInfo(activity.packageName, PackageManager.GET_PROVIDERS)
        .providers
        ?.flatMap { provider -> provider.authority.orEmpty().split(';') }
        ?.filter { it.isNotBlank() }
        ?.toSet()
        ?: emptySet()
    }.getOrNull()
  }

  private fun getDisplayName(uri: Uri): String? {
    return try {
      activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
        ?.use { cursor ->
          val index = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
          if (index >= 0 && cursor.moveToFirst()) cursor.getString(index) else null
        }
    } catch (_: Exception) {
      null
    }
  }

  private fun safeFileName(name: String): String {
    return name
      .ifBlank { "shared-file" }
      .replace(Regex("[^A-Za-z0-9._-]"), "_")
      .take(120)
  }

  private fun fallbackFileName(mimeType: String): String {
    val extension = MimeTypeMap.getSingleton().getExtensionFromMimeType(mimeType)
    return if (extension.isNullOrBlank()) "shared-file" else "shared.$extension"
  }

  private fun copyWithLimit(input: java.io.InputStream, output: FileOutputStream, limit: Long): Boolean {
    val buffer = ByteArray(8192)
    var copied = 0L
    while (true) {
      val read = input.read(buffer)
      if (read < 0) return true
      copied += read
      if (copied > limit) return false
      output.write(buffer, 0, read)
    }
  }

  private companion object {
    const val MAX_SHARED_FILE_BYTES = 64L * 1024L * 1024L
    const val REJECT_TOO_LARGE = "too_large"
    const val REJECT_UNREADABLE = "unreadable"
    const val SHIZUKU_PERMISSION_REQUEST_CODE = 3742
    const val SHIZUKU_USER_SERVICE_VERSION = 1
  }
}
