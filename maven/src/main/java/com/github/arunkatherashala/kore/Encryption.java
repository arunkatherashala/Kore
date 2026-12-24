package com.github.arunkatherashala.kore;

import javax.crypto.Cipher;
import javax.crypto.SecretKey;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;
import java.security.SecureRandom;
import java.util.Arrays;

/**
 * Encryption support: AES-256-GCM with PBKDF2 key derivation.
 * Feature 8: Encryption - enterprise-grade security for sensitive columns.
 * 
 * GCM mode provides both encryption and authentication.
 * PBKDF2 with SHA256 protects against brute-force attacks.
 */
public class Encryption {
    private static final String AES_GCM_ALGORITHM = "AES/GCM/NoPadding";
    private static final int GCM_TAG_LENGTH_BITS = 128;
    private static final int AES_KEY_SIZE_BITS = 256;
    private static final int SALT_SIZE_BYTES = 16;
    private static final int NONCE_SIZE_BYTES = 12;

    /**
     * Derive encryption key from password using PBKDF2-SHA256.
     * @param password User password
     * @param salt Random salt (16 bytes)
     * @param iterations PBKDF2 iterations (default: 100000)
     * @return 256-bit AES key
     */
    public static SecretKey deriveKey(String password, byte[] salt, int iterations) {
        if (password == null || salt == null) {
            throw new IllegalArgumentException("password and salt are required");
        }
        if (iterations < 1) {
            throw new IllegalArgumentException("iterations must be >= 1");
        }
        try {
            javax.crypto.SecretKeyFactory factory =
                javax.crypto.SecretKeyFactory.getInstance("PBKDF2WithHmacSHA256");
            javax.crypto.spec.PBEKeySpec spec =
                new javax.crypto.spec.PBEKeySpec(password.toCharArray(), salt, iterations, AES_KEY_SIZE_BITS);
            byte[] keyBytes = factory.generateSecret(spec).getEncoded();
            spec.clearPassword();
            return new SecretKeySpec(keyBytes, 0, keyBytes.length, "AES");
        } catch (Exception e) {
            throw new RuntimeException("Key derivation failed", e);
        }
    }

    /**
     * Generate random salt for key derivation.
     * @return 16-byte random salt
     */
    public static byte[] generateSalt() {
        byte[] salt = new byte[SALT_SIZE_BYTES];
        new SecureRandom().nextBytes(salt);
        return salt;
    }

    /**
     * Generate random nonce for GCM mode.
     * @return 12-byte random nonce
     */
    public static byte[] generateNonce() {
        byte[] nonce = new byte[NONCE_SIZE_BYTES];
        new SecureRandom().nextBytes(nonce);
        return nonce;
    }

    /**
     * Encrypt plaintext with AES-256-GCM.
     * @param plaintext Data to encrypt
     * @param key AES key (256-bit)
     * @param nonce GCM nonce (12 bytes)
     * @param aad Additional authenticated data (optional)
     * @return Ciphertext (includes GCM authentication tag)
     */
    public static byte[] encryptAes256Gcm(byte[] plaintext, SecretKey key, byte[] nonce, byte[] aad) {
        try {
            Cipher cipher = Cipher.getInstance(AES_GCM_ALGORITHM);
            GCMParameterSpec spec = new GCMParameterSpec(GCM_TAG_LENGTH_BITS, nonce);
            cipher.init(Cipher.ENCRYPT_MODE, key, spec);
            
            if (aad != null) {
                cipher.updateAAD(aad);
            }
            
            return cipher.doFinal(plaintext);
        } catch (Exception e) {
            throw new RuntimeException("Encryption failed", e);
        }
    }

    /**
     * Decrypt AES-256-GCM ciphertext.
     * @param ciphertext Encrypted data (includes GCM tag)
     * @param key AES key (256-bit)
     * @param nonce GCM nonce (12 bytes)
     * @param aad Additional authenticated data (optional)
     * @return Plaintext
     * @throws RuntimeException if authentication fails
     */
    public static byte[] decryptAes256Gcm(byte[] ciphertext, SecretKey key, byte[] nonce, byte[] aad) {
        try {
            Cipher cipher = Cipher.getInstance(AES_GCM_ALGORITHM);
            GCMParameterSpec spec = new GCMParameterSpec(GCM_TAG_LENGTH_BITS, nonce);
            cipher.init(Cipher.DECRYPT_MODE, key, spec);
            
            if (aad != null) {
                cipher.updateAAD(aad);
            }
            
            return cipher.doFinal(ciphertext);
        } catch (Exception e) {
            throw new RuntimeException("Decryption failed (authentication may have failed)", e);
        }
    }
}
