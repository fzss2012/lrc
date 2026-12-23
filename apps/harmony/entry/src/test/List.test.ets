import localUnitTest from './LocalUnit.test';
import protocolTest from './Protocol.test';
import windowModeTest from './WindowMode.test';
import conformanceTest from './Conformance.test';
import streamViewportTest from './StreamViewport.test';
import streamDraftTest from './StreamDraft.test';

export default function testsuite() {
  localUnitTest();
  protocolTest();
  windowModeTest();
  conformanceTest();
  streamViewportTest();
  streamDraftTest();
}
