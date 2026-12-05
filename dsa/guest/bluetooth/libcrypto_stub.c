// Copyright 2026 The DSA Authors
// SPDX-License-Identifier: Apache-2.0
//
// A link-time libcrypto.so naming the functions dsa-bluetooth calls in the platform's
// BoringSSL. Only the names matter: on the device the HAL loads the vendor partition's own
// libcrypto.so. A call missing here fails the link, so the list cannot drift from the code.

void AES_encrypt(void) {}
void AES_set_encrypt_key(void) {}
void BN_CTX_free(void) {}
void BN_CTX_new(void) {}
void BN_bin2bn(void) {}
void BN_bn2bin(void) {}
void BN_cmp(void) {}
void BN_free(void) {}
void BN_is_zero(void) {}
void BN_new(void) {}
void BN_num_bytes(void) {}
void CMAC_CTX_free(void) {}
void CMAC_CTX_new(void) {}
void CMAC_Final(void) {}
void CMAC_Init(void) {}
void CMAC_Update(void) {}
void ECDH_compute_key(void) {}
void EC_GROUP_get0_order(void) {}
void EC_KEY_free(void) {}
void EC_KEY_generate_key(void) {}
void EC_KEY_get0_group(void) {}
void EC_KEY_get0_private_key(void) {}
void EC_KEY_get0_public_key(void) {}
void EC_KEY_new_by_curve_name(void) {}
void EC_KEY_set_private_key(void) {}
void EC_POINT_free(void) {}
void EC_POINT_get_affine_coordinates_GFp(void) {}
void EC_POINT_is_on_curve(void) {}
void EC_POINT_mul(void) {}
void EC_POINT_new(void) {}
void EC_POINT_set_affine_coordinates_GFp(void) {}
void EVP_aes_128_cbc(void) {}
void OPENSSL_cleanse(void) {}
void RAND_bytes(void) {}
