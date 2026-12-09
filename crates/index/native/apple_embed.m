// Tiny C ABI over Apple's on-device NLContextualEmbedding (macOS 14+).
// Each call mean-pools the token vectors of one string and L2-normalizes the result.
// Callers serialize access to a handle; inference thread-safety is not documented.

#import <Foundation/Foundation.h>
#import <NaturalLanguage/NaturalLanguage.h>
#include <math.h>
#include <stdlib.h>

void *engram_nl_embedder_create(size_t *out_dim) {
    if (out_dim) *out_dim = 0;
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            @try {
                NLContextualEmbedding *emb =
                    [NLContextualEmbedding contextualEmbeddingWithLanguage:NLLanguageEnglish];
                if (emb == nil || !emb.hasAvailableAssets) return NULL;
                NSError *err = nil;
                if (![emb loadWithError:&err]) return NULL;
                if (emb.dimension == 0) {
                    [emb unload];
                    return NULL;
                }
                if (out_dim) *out_dim = (size_t)emb.dimension;
                return (__bridge_retained void *)emb;
            } @catch (NSException *ex) {
                (void)ex;
                if (out_dim) *out_dim = 0;
                return NULL;
            }
        }
    }
    return NULL;
}

int engram_nl_embedder_embed(void *handle, const char *utf8, size_t len, float *out_buf, size_t buf_len) {
    if (handle == NULL || utf8 == NULL || out_buf == NULL || len == 0 || buf_len == 0) return 0;
    if (@available(macOS 14.0, *)) {
        @autoreleasepool {
            double *acc = NULL;
            @try {
                NLContextualEmbedding *emb = (__bridge NLContextualEmbedding *)handle;
                if ((size_t)emb.dimension != buf_len) return 0;
                NSString *text = [[NSString alloc] initWithBytes:utf8 length:len encoding:NSUTF8StringEncoding];
                if (text == nil) return 0;
                text = [text stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
                if (text.length == 0) return 0;

                NSError *err = nil;
                NLContextualEmbeddingResult *result =
                    [emb embeddingResultForString:text language:NLLanguageEnglish error:&err];
                if (result == nil) return 0;

                acc = calloc(buf_len, sizeof(double));
                if (acc == NULL) return 0;
                __block size_t tokens = 0;
                __block BOOL bad = NO;
                [result enumerateTokenVectorsInRange:NSMakeRange(0, text.length)
                                          usingBlock:^(NSArray<NSNumber *> *vec, NSRange range, BOOL *stop) {
                    (void)range;
                    if (vec.count != buf_len) { bad = YES; *stop = YES; return; }
                    for (size_t i = 0; i < buf_len; i++) acc[i] += vec[i].doubleValue;
                    tokens++;
                }];
                int ok = 0;
                if (!bad && tokens > 0) {
                    double norm = 0.0;
                    for (size_t i = 0; i < buf_len; i++) {
                        acc[i] /= (double)tokens;
                        norm += acc[i] * acc[i];
                    }
                    norm = sqrt(norm);
                    if (norm > 1e-12 && isfinite(norm)) {
                        for (size_t i = 0; i < buf_len; i++) out_buf[i] = (float)(acc[i] / norm);
                        ok = 1;
                    }
                }
                free(acc);
                return ok;
            } @catch (NSException *ex) {
                (void)ex;
                free(acc);
                return 0;
            }
        }
    }
    return 0;
}

void engram_nl_embedder_destroy(void *handle) {
    if (handle == NULL) return;
    @autoreleasepool {
        @try {
            id obj = (__bridge_transfer id)handle;
            if (@available(macOS 14.0, *)) {
                if ([obj isKindOfClass:[NLContextualEmbedding class]]) {
                    [(NLContextualEmbedding *)obj unload];
                }
            }
            (void)obj;
        } @catch (NSException *ex) {
            (void)ex;
        }
    }
}
