package secret

import (
	"crypto/aes"
	"crypto/cipher"
	"crypto/ecdh"
	"crypto/hkdf"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"

	"github.com/tallesborges/zdx/apps/shared/protocol"
)

// sealInfo is the HKDF info of the sealing scheme. The Mini App's
// apps/web/src/lib/secretSeal.ts is the other side; change both together.
const sealInfo = "zdx-secret-v1"

// Scheme: the helper's ephemeral P-256 key K, the form's ephemeral key E.
// z = ECDH(E, K) (the 32-byte x coordinate, what WebCrypto deriveBits
// returns); key = HKDF-SHA256(z, salt = request id, info = sealInfo, 32);
// AES-256-GCM with a random 12-byte nonce and additional data
// "<id>\n<origin>". The plaintext is each field's value in request order,
// each a 4-byte big-endian length and the UTF-8 bytes.

// newKey makes the helper's ephemeral key.
func newKey() (*ecdh.PrivateKey, error) { return ecdh.P256().GenerateKey(rand.Reader) }

// publicKey is the key's public half as the protocol carries it.
func publicKey(k *ecdh.PrivateKey) string {
	return base64.RawURLEncoding.EncodeToString(k.PublicKey().Bytes())
}

// open decrypts a sealed answer into one value per field. The values are
// slices of plain, which the caller clears when done.
func open(k *ecdh.PrivateKey, id, origin string, fields int, sealed *protocol.SealedSecret) (values [][]byte, plain []byte, err error) {
	if err := sealed.Validate(); err != nil {
		return nil, nil, err
	}
	peerRaw, _ := base64.RawURLEncoding.DecodeString(sealed.PublicKey)
	iv, _ := base64.RawURLEncoding.DecodeString(sealed.IV)
	ct, _ := base64.RawURLEncoding.DecodeString(sealed.Ciphertext)
	peer, err := ecdh.P256().NewPublicKey(peerRaw)
	if err != nil {
		return nil, nil, fmt.Errorf("sealed public key: %w", err)
	}
	z, err := k.ECDH(peer)
	if err != nil {
		return nil, nil, err
	}
	defer clear(z)
	key, err := hkdf.Key(sha256.New, z, []byte(id), sealInfo, 32)
	if err != nil {
		return nil, nil, err
	}
	defer clear(key)
	block, err := aes.NewCipher(key)
	if err != nil {
		return nil, nil, err
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return nil, nil, err
	}
	plain, err = gcm.Open(nil, iv, ct, []byte(id+"\n"+origin))
	if err != nil {
		return nil, nil, errors.New("the sealed values do not open with this request's key")
	}
	values, err = split(plain, fields)
	if err != nil {
		clear(plain)
		return nil, nil, err
	}
	return values, plain, nil
}

// split reads the length-prefixed values.
func split(plain []byte, fields int) ([][]byte, error) {
	values := make([][]byte, 0, fields)
	rest := plain
	for range fields {
		if len(rest) < 4 {
			return nil, errors.New("the sealed values are truncated")
		}
		n := binary.BigEndian.Uint32(rest)
		rest = rest[4:]
		if uint64(n) > uint64(len(rest)) {
			return nil, errors.New("the sealed values are truncated")
		}
		values = append(values, rest[:n:n])
		rest = rest[n:]
	}
	if len(rest) != 0 {
		return nil, errors.New("the sealed values have extra data")
	}
	return values, nil
}
