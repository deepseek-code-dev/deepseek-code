#import <Foundation/Foundation.h>
#import <Security/Security.h>
#import <sys/socket.h>
#import <sys/un.h>
#import <unistd.h>

static NSDictionary *signingInfo(SecStaticCodeRef code) {
    CFDictionaryRef raw = NULL;
    if (SecCodeCopySigningInformation(code, kSecCSSigningInformation, &raw)) return nil;
    return CFBridgingRelease(raw);
}

bool dc_same_user(int fd) {
    uid_t uid;
    gid_t gid;
    return !getpeereid(fd, &uid, &gid) && uid == geteuid();
}

// Bind the *connected socket* to the managed, certificate-signed Helper. Never
// trust the PID in its JSON reply, a socket pathname, or a name match alone.
bool dc_trusted_helper(int fd) {
    @autoreleasepool {
        audit_token_t token;
        socklen_t len = sizeof(token);
        if (!dc_same_user(fd) ||
            getsockopt(fd, SOL_LOCAL, LOCAL_PEERTOKEN, &token, &len) || len != sizeof(token)) return false;
        NSDictionary *attrs = @{(__bridge NSString *)kSecGuestAttributeAudit:
            [NSData dataWithBytes:&token length:len]};
        SecCodeRef peer = NULL;
        if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attrs, 0, &peer)) return false;
        NSString *path = [NSHomeDirectory() stringByAppendingPathComponent:@"Applications/DeepSeek Computer Use.app"];
        SecStaticCodeRef installed = NULL;
        SecRequirementRef requirement = NULL;
        SecRequirementRef designated = NULL;
        bool valid = !SecStaticCodeCreateWithPath((__bridge CFURLRef)[NSURL fileURLWithPath:path], 0, &installed)
            && !SecRequirementCreateWithString(CFSTR("anchor apple generic and identifier \"ai.deepseek.code.computer-use\""), 0, &requirement)
            && !SecStaticCodeCheckValidity(installed, kSecCSStrictValidate, requirement)
            && !SecCodeCopyDesignatedRequirement(installed, 0, &designated)
            && !SecCodeCheckValidity(peer, 0, designated);
        if (valid) {
            NSString *key = (__bridge NSString *)kSecCodeInfoUnique;
            NSData *expected = signingInfo(installed)[key];
            valid = expected.length && [expected isEqualToData:signingInfo((SecStaticCodeRef)peer)[key]];
        }
        if (designated) CFRelease(designated);
        if (requirement) CFRelease(requirement);
        if (installed) CFRelease(installed);
        CFRelease(peer);
        return valid;
    }
}

// Compare the running code, not just the executable currently at its path.
CFStringRef dc_copy_pinned_identifier(pid_t pid, CFStringRef cdhash) {
    @autoreleasepool {
        NSDictionary *attrs = @{(__bridge NSString *)kSecGuestAttributePid: @(pid)};
        SecCodeRef app = NULL;
        if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attrs, 0, &app)) return NULL;
        NSDictionary *info = SecCodeCheckValidity(app, 0, NULL) ? nil : signingInfo((SecStaticCodeRef)app);
        CFRelease(app);
        NSData *hash = info[(__bridge NSString *)kSecCodeInfoUnique];
        NSString *name = info[(__bridge NSString *)kSecCodeInfoIdentifier];
        if (!name.length || hash.length != 20) return NULL;
        NSMutableString *hex = [NSMutableString stringWithCapacity:40];
        const unsigned char *bytes = hash.bytes;
        for (NSUInteger i = 0; i < hash.length; i++) [hex appendFormat:@"%02x", bytes[i]];
        return [hex isEqualToString:(__bridge NSString *)cdhash] ? CFBridgingRetain(name) : NULL;
    }
}
