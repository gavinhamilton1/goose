package io.github.gavinhamilton1.gosling

import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Arrangement
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawingPadding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.widthIn
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.text.KeyboardActions
import androidx.compose.foundation.text.KeyboardOptions
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.Button
import androidx.compose.material3.CircularProgressIndicator
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.OutlinedTextField
import androidx.compose.material3.Text
import androidx.compose.material3.TextButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.getValue
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clip
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.res.colorResource
import androidx.compose.ui.res.painterResource
import androidx.compose.ui.text.font.FontWeight
import androidx.compose.ui.text.input.ImeAction
import androidx.compose.ui.text.input.KeyboardType
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Dp
import androidx.compose.ui.unit.dp
import com.google.mlkit.vision.barcode.common.Barcode
import com.google.mlkit.vision.codescanner.GmsBarcodeScannerOptions
import com.google.mlkit.vision.codescanner.GmsBarcodeScanning

@Composable
fun PairingScreen(session: Session) {
    Column(
        Modifier
            .fillMaxSize()
            .safeDrawingPadding()
            .verticalScroll(rememberScrollState())
            .padding(24.dp),
        horizontalAlignment = Alignment.CenterHorizontally,
    ) {
        Column(
            Modifier.widthIn(max = 480.dp),
            verticalArrangement = Arrangement.spacedBy(20.dp),
            horizontalAlignment = Alignment.CenterHorizontally,
        ) {
            Mascot(120.dp)
            if (session.isPairing) Waiting(session.pairingCode) else Start(session)
        }
    }
}

@Composable
private fun Start(session: Session) {
    val context = LocalContext.current
    var code by remember { mutableStateOf("") }
    val pairWithText = {
        if (code.isNotBlank()) session.pair(code)
    }

    Text("Pair with your laptop", style = MaterialTheme.typography.headlineMedium)
    Hint("Share goose from your laptop, then scan the code it shows.")
    session.problem?.let { Problem(it) }
    Button(
        onClick = {
            val options = GmsBarcodeScannerOptions.Builder()
                .setBarcodeFormats(Barcode.FORMAT_QR_CODE)
                .build()
            GmsBarcodeScanning.getClient(context, options).startScan()
                .addOnSuccessListener { found -> found.rawValue?.let(session::pair) }
                .addOnFailureListener {
                    session.problem = "The scanner isn't available. Enter the code as text instead."
                }
        },
        modifier = Modifier.fillMaxWidth(),
    ) { Text("Scan code") }
    OutlinedTextField(
        value = code,
        onValueChange = { code = it },
        label = { Text("Or enter the code as text") },
        singleLine = true,
        keyboardOptions = KeyboardOptions(
            autoCorrectEnabled = false,
            // Keyboards don't learn from password fields, and this code is a secret.
            keyboardType = KeyboardType.Password,
            imeAction = ImeAction.Go,
        ),
        keyboardActions = KeyboardActions(onGo = { pairWithText() }),
        modifier = Modifier.fillMaxWidth(),
    )
    TextButton(onClick = pairWithText, enabled = code.isNotBlank()) { Text("Pair") }
    Hint("A paired phone can run commands on your laptop. Only pair your own.")
}

@Composable
private fun Waiting(code: String?) {
    if (code == null) {
        CircularProgressIndicator()
        Hint("Contacting your laptop…")
        return
    }
    Text("Does your laptop show this code?", style = MaterialTheme.typography.titleMedium)
    Text(code, style = MaterialTheme.typography.displayLarge, fontWeight = FontWeight.Bold)
    Hint("If it does, approve this phone on your laptop. If not, refuse it.")
}

@Composable
private fun Hint(text: String) {
    Text(
        text,
        textAlign = TextAlign.Center,
        color = MaterialTheme.colorScheme.onSurfaceVariant,
        style = MaterialTheme.typography.bodyMedium,
    )
}

@Composable
fun Problem(text: String) {
    Text(
        text,
        color = MaterialTheme.colorScheme.error,
        style = MaterialTheme.typography.bodyMedium,
        modifier = Modifier.fillMaxWidth(),
    )
}

@Composable
fun Mascot(size: Dp) {
    Image(
        painterResource(R.drawable.mascot),
        contentDescription = null,
        modifier = Modifier
            .size(size)
            .clip(RoundedCornerShape(size / 4))
            .background(colorResource(R.color.icon_background)),
    )
}
