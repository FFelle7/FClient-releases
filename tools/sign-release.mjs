// node tools/sign-release.mjs PATH_TO_JAR [stable|beta] [--self-test]
// node tools/sign-release.mjs PATH_TO_JAR [stable|beta] --verify
//
// Signs one JAR for one channel. The private key (PEM) comes in on standard input, the public half in
// FCLIENT_RELEASE_PUBLIC_KEY. --verify only needs the public half. A signature for one channel is worthless in the other launcher.
import {createHash, createPrivateKey, createPublicKey, generateKeyPairSync, sign, verify} from 'node:crypto';
import {readFileSync, writeFileSync} from 'node:fs';
import {basename} from 'node:path';
import {inflateRawSync} from 'node:zlib';

const NUMBER = '(?:0|[1-9]\\d*)';
const CHANNELS = {
    stable: {domain: 'FClient-jar-v1', versions: RegExp(`^${NUMBER}\\.${NUMBER}\\.${NUMBER}$`), example: '1.0.0'},
    beta: {domain: 'FClient-beta-v1', versions: RegExp(`^${NUMBER}\\.${NUMBER}\\.${NUMBER}-rc\\.[1-9]\\d*$`), example: '1.0.0-rc.1'}
};

/** The text of one file in a ZIP. */
function entry(zip, wanted) {
    let end = zip.length - 22;
    while (end >= 0 && zip.readUInt32LE(end) !== 0x06054b50) end--;
    if (end < 0) throw Error('Not a JAR file');
    let at = zip.readUInt32LE(end + 16);
    for (let left = zip.readUInt16LE(end + 10); left > 0; left--) {
        if (zip.readUInt32LE(at) !== 0x02014b50) throw Error('Damaged JAR file');
        const [name, extra, comment] = [28, 30, 32].map(offset => zip.readUInt16LE(at + offset));
        if (zip.toString('utf8', at + 46, at + 46 + name) === wanted) {
            const local = zip.readUInt32LE(at + 42);
            const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
            const data = zip.subarray(start, start + zip.readUInt32LE(at + 20));
            return (zip.readUInt16LE(at + 10) === 0 ? data : inflateRawSync(data, {maxOutputLength: 1 << 20})).toString('utf8');
        }
        at += 46 + name + extra + comment;
    }
    throw Error(`No ${wanted} in the JAR`);
}

const args = process.argv.slice(2);
const test = args.includes('--self-test');
const check = args.includes('--verify');
const [jar, channelName = 'stable', ...rest] = args.filter(arg => arg !== '--self-test' && arg !== '--verify');
const channel = Object.hasOwn(CHANNELS, channelName) && CHANNELS[channelName];
if (!jar || !channel || rest.length || (test && check)) throw Error('Usage: sign-release.mjs PATH_TO_JAR [stable|beta] [--self-test|--verify]');
const name = basename(jar);
const version = /^FClient-([\w.+-]+)\.jar$/.exec(name)?.[1];
if (!version) throw Error('Unexpected artifact name');
const file = readFileSync(jar);
const mod = JSON.parse(entry(file, 'fabric.mod.json'));
if (mod.id !== 'fclient' || mod.version !== version)
    throw Error(`${name} contains ${mod.id} ${mod.version}. The file name and the version inside must match`);
if (!test && !channel.versions.test(version))
    throw Error(`${version} is not a ${channelName} version. Expected something like ${channel.example}`);
const digest = createHash('sha256').update(file).digest('hex');
const message = Buffer.from(`${channel.domain}\n${name}\n${digest}\n`);
if (check) {
    if (!/^[a-f0-9]{64}$/i.test(process.env.FCLIENT_RELEASE_PUBLIC_KEY ?? '')) throw Error("Expected an Ed25519 public key as 64 hex digits");
    const x = Buffer.from(process.env.FCLIENT_RELEASE_PUBLIC_KEY, 'hex').toString('base64url');
    const pub = createPublicKey({key: {kty: 'OKP', crv: 'Ed25519', x}, format: 'jwk'});
    if (!verify(null, message, pub, readFileSync(jar + '.sig'))) throw Error(`${name} is not signed for ${channelName} with this key`);
    console.log(`${name}\n${channelName}, SHA-256 ${digest}`);
    process.exit();
}
const key = test ? generateKeyPairSync('ed25519').privateKey : createPrivateKey(readFileSync(0));
if (key.asymmetricKeyType !== 'ed25519') throw Error('Expected an Ed25519 key');
const pub = createPublicKey(key);
const hex = Buffer.from(pub.export({format: 'jwk'}).x, 'base64url').toString('hex');
if (!test && hex !== process.env.FCLIENT_RELEASE_PUBLIC_KEY?.toLowerCase())
    throw Error('Signer does not match the launcher public key');
const signature = sign(null, message, key);
if (!verify(null, message, pub, signature)) throw Error('Signature verification failed');
if (test) {
    console.log(JSON.stringify({name, digest, hex, signature: Array.from(signature)}));
} else {
    writeFileSync(jar + '.sig', signature, {flag: 'wx'});
    console.log(`${name}\n${channelName}, SHA-256 ${digest}`);
}
