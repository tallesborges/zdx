package secret

import (
	"bytes"
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/hkdf"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"testing"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// seal is the form's side, for tests: it seals values to the helper's
// public key.
func seal(helperPub []byte, id, origin string, values [][]byte) (*protocol.SealedSecret, error) {
	peer, err := ecdh.P256().NewPublicKey(helperPub)
	if err != nil {
		return nil, err
	}
	e, err := newKey()
	if err != nil {
		return nil, err
	}
	z, err := e.ECDH(peer)
	if err != nil {
		return nil, err
	}
	key, err := hkdf.Key(sha256.New, z, []byte(id), sealInfo, 32)
	if err != nil {
		return nil, err
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, err
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return nil, err
	}
	var plain []byte
	for _, v := range values {
		plain = binary.BigEndian.AppendUint32(plain, uint32(len(v)))
		plain = append(plain, v...)
	}
	iv := make([]byte, 12)
	if _, err := rand.Read(iv); err != nil {
		return nil, err
	}
	enc := base64.RawURLEncoding.EncodeToString
	return &protocol.SealedSecret{PublicKey: enc(e.PublicKey().Bytes()), IV: enc(iv), Ciphertext: enc(gcm.Seal(nil, iv, plain, []byte(id+"\n"+origin)))}, nil
}

func TestSealedValuesOpenOnlyForTheirRequest(t *testing.T) {
	t.Parallel()
	k, err := newKey()
	if err != nil {
		t.Fatal(err)
	}
	id, origin := "s_AAAAAAAAAAAAAAAAAAAAAA", "https://login.example.com"
	want := [][]byte{[]byte("correct horse"), []byte(""), []byte("123 456 ✓")}
	sealed, err := seal(k.PublicKey().Bytes(), id, origin, want)
	if err != nil {
		t.Fatal(err)
	}
	values, plain, err := open(k, id, origin, 3, sealed)
	if err != nil {
		t.Fatal(err)
	}
	for i := range want {
		if !bytes.Equal(values[i], want[i]) {
			t.Fatalf("value %d = %q", i, values[i])
		}
	}
	clear(plain)
	if len(values[0]) > 0 && values[0][0] != 0 {
		t.Fatal("values do not share the cleared buffer")
	}
	if _, _, err := open(k, id, "https://other.example", 3, sealed); err == nil {
		t.Fatal("opened with another origin")
	}
	if _, _, err := open(k, "s_BBBBBBBBBBBBBBBBBBBBBB", origin, 3, sealed); err == nil {
		t.Fatal("opened with another request id")
	}
	if _, _, err := open(k, id, origin, 2, sealed); err == nil {
		t.Fatal("opened with the wrong field count")
	}
	other, _ := newKey()
	if _, _, err := open(other, id, origin, 3, sealed); err == nil {
		t.Fatal("opened with another key")
	}
}

// The Mini App's sealing (apps/web/src/lib/secretSeal.ts, run under bun)
// opens here: a vector sealed to a fixed helper key.
func TestOpensWhatTheMiniAppSeals(t *testing.T) {
	t.Parallel()
	d := sha256.Sum256([]byte("zdx-secret-test-key"))
	k, err := ecdh.P256().NewPrivateKey(d[:])
	if err != nil {
		t.Fatal(err)
	}
	if publicKey(k) != "BK1wvOz6ZTIaVM-VtR4QVDO6oTRaqptdTW89SQfdf44tFMvviVfMWnzmeK4Y12DhWMNxVeRVzUBALJ-sDJ8u1o8" {
		t.Fatalf("fixed key changed: %s", publicKey(k))
	}
	sealed := &protocol.SealedSecret{
		PublicKey:  "BMd9LS3jtHe5vU72s1wLLo0-lpSAsnMu8j3rM3yr8C4fSbG9JmUTnqjhlg3Z9UW0L2grAmmI1KeO4W83E5cvR3I",
		IV:         "Gk7eUmErTAyqyBV2",
		Ciphertext: "zBISvlvmV84UVlbkTneAOeyVKeqCnv1BRKWQRgUpM9nEOoZTskO_gtokUyCA",
	}
	values, plain, err := open(k, "s_AAAAAAAAAAAAAAAAAAAAAA", "https://login.example.com", 3, sealed)
	if err != nil {
		t.Fatal(err)
	}
	defer clear(plain)
	if string(values[0]) != "hunter2 ✓" || len(values[1]) != 0 || string(values[2]) != "123456" {
		t.Fatalf("values %q", values)
	}
}
