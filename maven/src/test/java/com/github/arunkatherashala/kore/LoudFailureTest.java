package com.github.arunkatherashala.kore;

import static org.junit.Assert.*;

import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import javax.crypto.Mac;
import javax.crypto.SecretKey;
import javax.crypto.spec.SecretKeySpec;
import org.junit.Test;

/** Exit tests J1-J3 (docs/reviews/PR_SDK_LOUD_FAILURE.md). */
public class LoudFailureTest {

    // Independent PBKDF2-HMAC-SHA256, one iteration, 32 bytes: HMAC(P, S || 0x00000001).
    private static byte[] pbkdf2OneIteration(String password, byte[] salt) throws Exception {
        Mac mac = Mac.getInstance("HmacSHA256");
        mac.init(new SecretKeySpec(password.getBytes(StandardCharsets.UTF_8), "HmacSHA256"));
        mac.update(salt);
        mac.update(new byte[] {0, 0, 0, 1});
        return mac.doFinal();
    }

    @Test
    public void j1_deriveKeyUsesPassword() throws Exception {
        byte[] salt = "0123456789abcdef".getBytes(StandardCharsets.UTF_8);
        SecretKey a = Encryption.deriveKey("correct horse", salt, 1);
        SecretKey b = Encryption.deriveKey("correct horse", salt, 1);
        SecretKey c = Encryption.deriveKey("wrong horse", salt, 1);
        assertArrayEquals("same inputs must give the same key", a.getEncoded(), b.getEncoded());
        assertFalse("different password must give a different key",
            Arrays.equals(a.getEncoded(), c.getEncoded()));
        assertArrayEquals(pbkdf2OneIteration("correct horse", salt), a.getEncoded());
        assertEquals(32, a.getEncoded().length);
    }

    @Test
    public void j2_encryptDecryptRoundTripAndWrongPasswordFails() {
        byte[] salt = Encryption.generateSalt();
        byte[] nonce = Encryption.generateNonce();
        byte[] plain = "secret rows".getBytes(StandardCharsets.UTF_8);
        SecretKey k1 = Encryption.deriveKey("pw", salt, 1000);
        byte[] ct = Encryption.encryptAes256Gcm(plain, k1, nonce, null);
        SecretKey k2 = Encryption.deriveKey("pw", salt, 1000);
        assertArrayEquals(plain, Encryption.decryptAes256Gcm(ct, k2, nonce, null));
        SecretKey bad = Encryption.deriveKey("not pw", salt, 1000);
        try {
            Encryption.decryptAes256Gcm(ct, bad, nonce, null);
            fail("wrong password must not decrypt");
        } catch (RuntimeException expected) {
            // authentication failure
        }
    }

    @Test(expected = UnsupportedOperationException.class)
    public void j3_readAtVersionDoesNotReturnLatest() {
        KoreReader.readAtVersion(new byte[] {1, 2, 3}, 0L);
    }
}
