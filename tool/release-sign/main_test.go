package main

import (
	"crypto/ed25519"
	"os"
	"strings"
	"testing"
)

const digest = "ABCDEF0123456789abcdef0123456789abcdef0123456789abcdef0123456789"

func capture(t *testing.T, args ...string) (int, string) {
	t.Helper()
	out, _ := os.CreateTemp(t.TempDir(), "out")
	errOut, _ := os.CreateTemp(t.TempDir(), "err")
	code := run(args, out, errOut)
	data, _ := os.ReadFile(out.Name())
	return code, strings.TrimSpace(string(data))
}

func TestSignedMessageMatchesTheAppsVerifier(t *testing.T) {
	// Same bytes as UpdateSignature.message in the Dart app, digest lowercased.
	want := "meliora-update/v1\nmeliora-desktop\n1.0.44+39\nmacos\n" + strings.ToLower(digest)
	if got := string(Message("meliora-desktop", "1.0.44+39", "macos", digest)); got != want {
		t.Fatalf("message = %q", got)
	}
}

func TestKeygenSignAndVerify(t *testing.T) {
	_, out := capture(t, "keygen")
	var priv, pub string
	for _, line := range strings.Split(out, "\n") {
		if v, ok := strings.CutPrefix(line, "private="); ok {
			priv = v
		}
		if v, ok := strings.CutPrefix(line, "public="); ok {
			pub = v
		}
	}
	t.Setenv("MELIORA_RELEASE_SIGNING_KEY", priv)

	if code, got := capture(t, "pub"); code != 0 || got != pub {
		t.Fatalf("pub = %d %q, want %q", code, got, pub)
	}
	code, sig := capture(t, "sign", "-app", "meliora-desktop", "-version", "1.0.44+39", "-platform", "macos", "-sha256", digest)
	if code != 0 {
		t.Fatalf("sign exit %d", code)
	}
	pubBytes, _ := enc.DecodeString(pub)
	sigBytes, err := enc.DecodeString(sig)
	if err != nil || !ed25519.Verify(pubBytes, Message("meliora-desktop", "1.0.44+39", "macos", digest), sigBytes) {
		t.Fatal("signature does not verify")
	}
	// Bound to every field: a different version or platform must not verify.
	if ed25519.Verify(pubBytes, Message("meliora-desktop", "1.0.43+38", "macos", digest), sigBytes) ||
		ed25519.Verify(pubBytes, Message("meliora-desktop", "1.0.44+39", "windows", digest), sigBytes) {
		t.Fatal("signature verified for another version or platform")
	}
}

func TestSignRefusesWithoutAKeyOrBadInput(t *testing.T) {
	t.Setenv("MELIORA_RELEASE_SIGNING_KEY", "")
	if code, _ := capture(t, "sign", "-app", "a", "-version", "v", "-platform", "p", "-sha256", digest); code != 78 {
		t.Fatalf("no key exit = %d", code)
	}
	t.Setenv("MELIORA_RELEASE_SIGNING_KEY", "short")
	if code, _ := capture(t, "pub"); code != 78 {
		t.Fatalf("bad key exit = %d", code)
	}
	if code, _ := capture(t, "sign", "-app", "a"); code != 64 {
		t.Fatalf("missing flags exit = %d", code)
	}
}
