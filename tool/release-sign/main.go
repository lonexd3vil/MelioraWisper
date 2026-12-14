// Command release-sign makes and checks the publisher's Ed25519 signature over
// one release file, and generates the key pair.
//
//	release-sign keygen                       prints "private=<seed>" and "public=<key>"
//	release-sign pub                          prints the public key for MELIORA_RELEASE_SIGNING_KEY
//	release-sign sign -app A -version V -platform P -sha256 H
//
// Keys are base64url without padding. The private key is the 32-byte Ed25519
// seed, read from MELIORA_RELEASE_SIGNING_KEY; it lives on the publisher's
// machine and in the release project's CircleCI environment, never in the
// repository. The public key is
// what builds pin as MELIORA_RELEASE_PUBLIC_KEY.
//
// The signed bytes are exactly lib/services/updates/update_signature.dart's
// message: "meliora-update/v1\n<app>\n<version>\n<platform>\n<lowercase sha256>".
package main

import (
	"crypto/ed25519"
	"crypto/rand"
	"encoding/base64"
	"flag"
	"fmt"
	"os"
	"strings"
)

var enc = base64.RawURLEncoding

// Message is the byte string that is signed and verified.
func Message(app, version, platform, sha256 string) []byte {
	return []byte("meliora-update/v1\n" + app + "\n" + version + "\n" + platform + "\n" + strings.ToLower(sha256))
}

func loadKey() (ed25519.PrivateKey, error) {
	raw := strings.TrimSpace(os.Getenv("MELIORA_RELEASE_SIGNING_KEY"))
	if raw == "" {
		return nil, fmt.Errorf("MELIORA_RELEASE_SIGNING_KEY is not set")
	}
	seed, err := enc.DecodeString(strings.TrimRight(raw, "="))
	if err != nil || len(seed) != ed25519.SeedSize {
		return nil, fmt.Errorf("MELIORA_RELEASE_SIGNING_KEY must be a base64url %d-byte seed", ed25519.SeedSize)
	}
	return ed25519.NewKeyFromSeed(seed), nil
}

func run(args []string, out, errOut *os.File) int {
	if len(args) == 0 {
		fmt.Fprintln(errOut, "usage: release-sign keygen | pub | sign -app A -version V -platform P -sha256 H")
		return 64
	}
	switch args[0] {
	case "keygen":
		pub, priv, err := ed25519.GenerateKey(rand.Reader)
		if err != nil {
			fmt.Fprintln(errOut, "release-sign:", err)
			return 1
		}
		fmt.Fprintf(out, "private=%s\npublic=%s\n", enc.EncodeToString(priv.Seed()), enc.EncodeToString(pub))
	case "pub":
		key, err := loadKey()
		if err != nil {
			fmt.Fprintln(errOut, "release-sign:", err)
			return 78
		}
		fmt.Fprintln(out, enc.EncodeToString(key.Public().(ed25519.PublicKey)))
	case "sign":
		fs := flag.NewFlagSet("sign", flag.ContinueOnError)
		fs.SetOutput(errOut)
		app := fs.String("app", "", "app id")
		version := fs.String("version", "", "version")
		platform := fs.String("platform", "", "platform")
		sha := fs.String("sha256", "", "file digest, hex")
		if err := fs.Parse(args[1:]); err != nil {
			return 64
		}
		if *app == "" || *version == "" || *platform == "" || len(*sha) != 64 {
			fmt.Fprintln(errOut, "release-sign: -app, -version, -platform and a 64-hex -sha256 are required")
			return 64
		}
		key, err := loadKey()
		if err != nil {
			fmt.Fprintln(errOut, "release-sign:", err)
			return 78
		}
		fmt.Fprintln(out, enc.EncodeToString(ed25519.Sign(key, Message(*app, *version, *platform, *sha))))
	default:
		fmt.Fprintf(errOut, "release-sign: unknown command %q\n", args[0])
		return 64
	}
	return 0
}

func main() { os.Exit(run(os.Args[1:], os.Stdout, os.Stderr)) }
