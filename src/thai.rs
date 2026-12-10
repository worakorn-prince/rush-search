//! Thai lexical utilities for word segmentation and tone-tolerant matching.
//!
//! The segmentation logic and the [`THAI_DEFAULT_WORDS`] dictionary are ported
//! from `worakorn-prince/thai-fts` (`src/core/segment.ts`, MIT License) by the
//! same author: maximal-munch matching against the built-in dictionary with a
//! syllable heuristic fallback for unknown runs. The port stays deterministic
//! and dependency-free, and segmentation never drops characters.
//!
//! Thai text is normally written without spaces between words, so SQLite's
//! tokenizer cannot see word boundaries on its own. [`segment_for_index`]
//! inserts spaces between Thai words at index time, and
//! [`loose_form`] provides a tone-tolerant form used only as a search rescue.
//!
//! Limitation: [`normalize_thai_input`] does not perform Unicode NFC
//! normalization (no NFC crate is used in this project); it only strips the
//! four zero-width/format characters U+200B, U+200C, U+200D and U+FEFF.

use std::collections::HashSet;
use std::sync::OnceLock;

/// Built-in Thai dictionary words used by the maximal-munch segmenter.
///
/// Ported verbatim from `THAI_DEFAULT_WORDS` in `worakorn-prince/thai-fts`
/// (`src/core/segment.ts`, MIT License), including the legal and literary
/// seed groups. Entries keep their real tone marks because segmentation runs
/// on raw text; tone tolerance is [`loose_form`]'s job.
pub const THAI_DEFAULT_WORDS: &[&str] = &[
    // dev / tech / infrastructure
    "ระบบ",
    "เซิร์ฟเวอร์",
    "ฐานข้อมูล",
    "ข้อมูล",
    "ความจำ",
    "หน่วยความจำ",
    "โปรแกรม",
    "แอปพลิเคชัน",
    "แอป",
    "ไฟล์",
    "โฟลเดอร์",
    "โค้ด",
    "ฟังก์ชัน",
    "คลาส",
    "เมธอด",
    "ตัวแปร",
    "โมดูล",
    "มอดูล",
    "สตริง",
    "อาร์เรย์",
    "แพ็กเกจ",
    "แพ็กเก็ต",
    "ไลบรารี",
    "รันไทม์",
    "เวอร์ชัน",
    "สคริปต์",
    "เอพีไอ",
    "เอ็นจิน",
    "คีย์",
    "ค่า",
    "โทเคน",
    "ตาราง",
    "คอลัมน์",
    "แถว",
    "ดัชนี",
    "สคีมา",
    "เคียวรี",
    "ควิวรี",
    "ทรานแซกชัน",
    "เครือข่าย",
    "อินเทอร์เน็ต",
    "เบราว์เซอร์",
    "เว็บไซต์",
    "รหัสผ่าน",
    "ผู้ใช้",
    "บัญชี",
    "อีเมล",
    "ล็อก",
    "ล็อกอิน",
    "ดีบั๊ก",
    "บั๊ก",
    "บัค",
    "โอเพนซอร์ส",
    "เดสก์ท็อป",
    "โมบาย",
    "คลาวด์",
    "โปรเซส",
    "เธรด",
    "พาร์เซอร์",
    "คอมไพเลอร์",
    "ลิงก์",
    "แมป",
    "เครื่องมือ",
    "ภาษา",
    "พร้อม",
    "รองรับ",
    // commands / actions
    "ติดตั้ง",
    "ถอนการติดตั้ง",
    "ติดตัง",
    "เปิดใช้งาน",
    "ปิดใช้งาน",
    "อัปเดต",
    "อัปเกรด",
    "ดาวน์เกรด",
    "ดาวน์โหลด",
    "อัปโหลด",
    "กู้คืน",
    "สำรอง",
    "บันทึก",
    "ลบ",
    "แก้ไข",
    "สร้าง",
    "เขียน",
    "อ่าน",
    "ค้นหา",
    "กรอง",
    "เรียง",
    "จัดเรียง",
    "เชื่อมต่อ",
    "แยก",
    "รวม",
    "เพิ่ม",
    "ลด",
    "คูณ",
    "หาร",
    "บวก",
    "ส่ง",
    "รับ",
    "เปิด",
    "ปิด",
    "หยุด",
    "พัก",
    "ต่อ",
    "ข้าม",
    "ยกเลิก",
    "กด",
    "คลิก",
    "พิมพ์",
    "ใส่",
    "แทรก",
    "คัดลอก",
    "วาง",
    "ย้าย",
    "เปลี่ยน",
    "แปลง",
    "แปล",
    "รัน",
    "เทสต์",
    "ทดสอบ",
    "เรียก",
    "เรียกใช้",
    "แสดง",
    "ซ่อน",
    "ตรวจ",
    "ตรวจสอบ",
    "ตั้งค่า",
    "กำหนด",
    "อนุญาต",
    "ปฏิเสธ",
    "เริ่ม",
    "เริ่มต้น",
    "คืนค่า",
    "รีเซ็ต",
    "เรียนรู้",
    "จำ",
    "ทำงาน",
    "พยายาม",
    "ลอง",
    "ต้องการ",
    "อยากได้",
    "เข้าใจ",
    "ตอบ",
    "ถาม",
    "ช่วย",
    "ดีพลอย",
    // generic common words
    "เวลา",
    "งาน",
    "คน",
    "วัน",
    "ศุกร์",
    "บ่าย",
    "โมง",
    "สาม",
    "หลัง",
    "ใหม่",
    "เก่า",
    "เร็ว",
    "ช้า",
    "ดี",
    "ง่าย",
    "ยาก",
    "ใหญ่",
    "เล็ก",
    "มาก",
    "น้อย",
    "ทุก",
    "บาง",
    "เสร็จ",
    "การ",
    "ของ",
    "และ",
    "หรือ",
    "ที่",
    "ให้",
    "ไม่",
    "ใน",
    "มี",
    "คือ",
    "ไป",
    "มา",
    "ด้วย",
    "อะไร",
    "ทำ",
    "เป็น",
    "อยู่",
    "จาก",
    "กับ",
    "ว่า",
    "นี้",
    "นั้น",
    "โดย",
    "ครับ",
    "ค่ะ",
    "ต้อง",
    "ยัง",
    "เพื่อ",
    "แบบ",
    "นะ",
    "เลย",
    "ก็",
    "แต่",
    "ถ้า",
    "ผม",
    "ฉัน",
    "คุณ",
    "เรา",
    "เขา",
    "มัน",
    "ใช้",
    "ข้าว",
    "ผัด",
    "อร่อย",
    "แมว",
    "กิน",
    "ปลา",
    "น้ำ",
    "บ้าน",
    "เมือง",
    "เพื่อน",
    "ร้าน",
    "เงิน",
    "บริการ",
    "รายเดือน",
    "อาหาร",
    "ทะเล",
    "นั่ง",
    "กลางวัน",
    "ดื้อ",
    "ยอม",
    "ฟัง",
    "ใคร",
    "แพ้",
    "เผ็ด",
    // numbers & quantities
    "ศูนย์",
    "หนึ่ง",
    "สอง",
    "สี่",
    "ห้า",
    "หก",
    "เจ็ด",
    "แปด",
    "เก้า",
    "สิบ",
    "ยี่สิบ",
    "สามสิบ",
    "สี่สิบ",
    "ห้าสิบ",
    "ร้อย",
    "พัน",
    "หมื่น",
    "แสน",
    "ล้าน",
    "ครึ่ง",
    "คู่",
    "เดี่ยว",
    "เดียว",
    "เท่า",
    "เท่ากับ",
    "มากกว่า",
    "น้อยกว่า",
    "ครึ่งหนึ่ง",
    "หนึ่งเดียว",
    // time
    "เช้า",
    "สาย",
    "เที่ยง",
    "เย็น",
    "ค่ำ",
    "กลางคืน",
    "เที่ยงคืน",
    "เที่ยงวัน",
    "ตอนเช้า",
    "ตอนเย็น",
    "กลางดึก",
    "รุ่งเช้า",
    "ยามเช้า",
    "ยามเย็น",
    "พรุ่งนี้",
    "มะรืน",
    "เมื่อวาน",
    "วานนี้",
    "วันนี้",
    "วันวาน",
    "วันพรุ่งนี้",
    "อาทิตย์",
    "จันทร์",
    "อังคาร",
    "พุธ",
    "พฤหัสบดี",
    "เสาร์",
    "เดือน",
    "ปี",
    "สัปดาห์",
    "นาที",
    "วินาที",
    "ชั่วโมง",
    "ปัจจุบัน",
    "อดีต",
    "อนาคต",
    "ทันที",
    "ภายหลัง",
    "ต่อมา",
    "ก่อนหน้า",
    "บ่อย",
    "บ่อยครั้ง",
    "เสมอ",
    "บางครั้ง",
    "บางที",
    "นาน",
    "เนิ่นนาน",
    "ชั่วครู่",
    "เดี๋ยว",
    "ตลอด",
    "ต่อเนื่อง",
    "ช่วง",
    "ระยะ",
    "ตอน",
    "ต้นเดือน",
    "กลางเดือน",
    "ปลายเดือน",
    "วันอาทิตย์",
    "วันจันทร์",
    "วันอังคาร",
    "วันพุธ",
    "วันพฤหัสบดี",
    "วันศุกร์",
    "วันเสาร์",
    // pronouns & people
    "เธอ",
    "ท่าน",
    "ทุกคน",
    "ตัวเอง",
    "ตัวฉัน",
    "ตัวคุณ",
    "บางคน",
    "พวกเขา",
    "พวกเรา",
    "นักเรียน",
    "นักศึกษา",
    "อาจารย์",
    "ครู",
    "หมอ",
    "พยาบาล",
    "ตำรวจ",
    "ทหาร",
    "ประชาชน",
    "ชาวบ้าน",
    "เพื่อนบ้าน",
    "เพื่อนร่วมงาน",
    "ลูกค้า",
    "ผู้ซื้อ",
    "ผู้ขาย",
    "เจ้าของ",
    "ผู้จัดการ",
    "พนักงาน",
    "ประชากร",
    "ผู้ใหญ่",
    "เด็ก",
    "ผู้หญิง",
    "ผู้ชาย",
    "ชาย",
    "หญิง",
    "นักกีฬา",
    "นักร้อง",
    "นักแสดง",
    "นักเขียน",
    "ศิลปิน",
    "ช่าง",
    "พ่อครัว",
    "ผู้นำ",
    // family
    "พ่อ",
    "แม่",
    "พี่",
    "น้อง",
    "ปู่",
    "ย่า",
    "ตา",
    "ยาย",
    "ลุง",
    "ป้า",
    "น้า",
    "อา",
    "ลูก",
    "หลาน",
    "สามี",
    "ภรรยา",
    "ครอบครัว",
    "ญาติ",
    "พี่ชาย",
    "พี่สาว",
    "น้องชาย",
    "น้องสาว",
    "ลูกชาย",
    "ลูกสาว",
    "ลูกสะใภ้",
    "ลูกเขย",
    "พ่อตา",
    "แม่ยาย",
    "เชื้อสาย",
    "วงศ์ตระกูล",
    // body
    "ศีรษะ",
    "หัว",
    "ขน",
    "หู",
    "จมูก",
    "ปาก",
    "ฟัน",
    "ลิ้น",
    "คาง",
    "แก้ม",
    "คิ้ว",
    "หน้าผาก",
    "คอ",
    "ไหล่",
    "แขน",
    "มือ",
    "นิ้ว",
    "ฝ่ามือ",
    "ข้อมือ",
    "อก",
    "ท้อง",
    "สะโพก",
    "ขา",
    "เข่า",
    "เท้า",
    "ส้นเท้า",
    "หัวใจ",
    "ปอด",
    "ตับ",
    "ไต",
    "กระเพาะ",
    "ลำไส้",
    "สมอง",
    "กระดูก",
    "กล้ามเนื้อ",
    "ผิวหนัง",
    "เลือด",
    "เนื้อ",
    "ตัว",
    "ร่างกาย",
    "เอว",
    "หน้าแข้ง",
    // food & drink
    "ผัก",
    "ผลไม้",
    "เนื้อหมู",
    "เนื้อวัว",
    "เนื้อไก่",
    "ไข่",
    "นม",
    "เนย",
    "เกลือ",
    "ซอส",
    "น้ำปลา",
    "น้ำมัน",
    "พริก",
    "กระเทียม",
    "หัวหอม",
    "ขิง",
    "ตะไคร้",
    "ใบมะกรูด",
    "มะนาว",
    "มะพร้าว",
    "กล้วย",
    "มะม่วง",
    "ส้ม",
    "แอปเปิล",
    "องุ่น",
    "ทุเรียน",
    "มังคุด",
    "เงาะ",
    "ลำไย",
    "ขนุน",
    "ขนม",
    "ขนมปัง",
    "เค้ก",
    "ชา",
    "กาแฟ",
    "น้ำแข็ง",
    "เครื่องดื่ม",
    "ก๋วยเตี๋ยว",
    "ผัดไทย",
    "ส้มตำ",
    "ต้มยำ",
    "แกงเขียวหวาน",
    "แกงเผ็ด",
    "ข้าวผัด",
    "ข้าวต้ม",
    "ข้าวมันไก่",
    "ไข่เจียว",
    "ไข่ดาว",
    "ไก่ย่าง",
    "สลัด",
    "ซุป",
    "ต้มจืด",
    "ข้าวเหนียว",
    "เส้นหมี่",
    "วุ้นเส้น",
    "ข้าวโพด",
    "ถั่ว",
    "แป้ง",
    "กับข้าว",
    "ของหวาน",
    "ของว่าง",
    "อาหารเช้า",
    "อาหารกลางวัน",
    "อาหารเย็น",
    "เครื่องปรุง",
    "ใบโหระพา",
    "สะระแหน่",
    "แตงกวา",
    "มะเขือเทศ",
    "ฟักทอง",
    "บวบ",
    // animals
    "หมา",
    "สุนัข",
    "วัว",
    "ควาย",
    "หมู",
    "ไก่",
    "เป็ด",
    "ห่าน",
    "นก",
    "แมลง",
    "มด",
    "ผึ้ง",
    "แมงมุม",
    "กุ้ง",
    "ปู",
    "ปลาหมึก",
    "หอย",
    "กบ",
    "คางคก",
    "เต่า",
    "งู",
    "จระเข้",
    "กิ้งก่า",
    "หนู",
    "กระต่าย",
    "ช้าง",
    "เสือ",
    "สิงโต",
    "เสือโคร่ง",
    "เสือดาว",
    "แรด",
    "ยีราฟ",
    "ม้าลาย",
    "ม้า",
    "อูฐ",
    "กวาง",
    "ค้างคาว",
    "นกฮูก",
    "นกแก้ว",
    "นกพิราบ",
    "นกกระจอก",
    "หงส์",
    "ผีเสื้อ",
    "จิ้งหรีด",
    "ปลวก",
    "แมลงสาบ",
    "ยุง",
    "แมลงวัน",
    "งูเหลือม",
    "งูเห่า",
    "ตะขาบ",
    "กุ้งฝอย",
    "ปลาไหล",
    "ลิง",
    // nature & environment
    "ป่า",
    "ภูเขา",
    "แม่น้ำ",
    "ลำธาร",
    "คลอง",
    "บึง",
    "หนอง",
    "ทุ่งนา",
    "นาข้าว",
    "ไพร",
    "สวน",
    "ต้นไม้",
    "ใบไม้",
    "ดอกไม้",
    "หญ้า",
    "ราก",
    "ลำต้น",
    "กิ่ง",
    "พืช",
    "ดิน",
    "ทราย",
    "โคลน",
    "หิน",
    "ศิลา",
    "ท้องฟ้า",
    "ดาว",
    "ดวงจันทร์",
    "พระจันทร์",
    "พระอาทิตย์",
    "แสงแดด",
    "แดด",
    "รุ้ง",
    "หมอก",
    "น้ำค้าง",
    "ฝน",
    "หิมะ",
    "ลม",
    "พายุ",
    "ฟ้าร้อง",
    "ฟ้าผ่า",
    "ฟ้าแลบ",
    "พายุฝน",
    "น้ำท่วม",
    "ภัยแล้ง",
    "แผ่นดินไหว",
    "ธรรมชาติ",
    "สิ่งแวดล้อม",
    "ระบบนิเวศ",
    "อากาศ",
    "ภูมิอากาศ",
    "ป่าไม้",
    // weather & temperature
    "ร้อน",
    "หนาว",
    "อบอุ่น",
    "ชื้น",
    "แห้ง",
    "ฝนตก",
    "แดดจัด",
    "มืดครึ้ม",
    "ปลอดโปร่ง",
    // directions & positions
    "เหนือ",
    "ใต้",
    "ออก",
    "ตก",
    "ตะวันออก",
    "ตะวันตก",
    "ทิศ",
    "ซ้าย",
    "ขวา",
    "บน",
    "ล่าง",
    "นอก",
    "ข้าง",
    "ข้างใน",
    "ข้างนอก",
    "ฝั่ง",
    "กลาง",
    "ตรงกลาง",
    "ริม",
    "ขอบ",
    "มุม",
    "ปลาย",
    "เชิง",
    "ยอด",
    "ฐาน",
    "ก้น",
    "ลึก",
    "ตื้น",
    "สูง",
    "ต่ำ",
    "ไกล",
    "ใกล้",
    "ที่นี่",
    "ที่นั่น",
    "ที่ไหน",
    "ทาง",
    "ด้าน",
    "ต้น",
    "ท้าย",
    // colors
    "แดง",
    "ชมพู",
    "เหลือง",
    "เขียว",
    "น้ำเงิน",
    "ฟ้า",
    "ม่วง",
    "เทา",
    "ดำ",
    "ขาว",
    "ครีม",
    "ทอง",
    "สี",
    "สีสัน",
    "เข้ม",
    "จาง",
    "สว่าง",
    "มืด",
    "หลากสี",
    // feelings & emotions
    "ดีใจ",
    "เสียใจ",
    "สุขใจ",
    "ทุกข์ใจ",
    "สนุก",
    "เบื่อ",
    "เหนื่อย",
    "เพลีย",
    "สบายใจ",
    "ท้อ",
    "แค้น",
    "โกรธ",
    "เกลียด",
    "รัก",
    "ชอบ",
    "กลัว",
    "กังวล",
    "ห่วง",
    "ตื่นเต้น",
    "ตกใจ",
    "อาย",
    "เขิน",
    "อิจฉา",
    "สงสาร",
    "สงบใจ",
    "ใจเย็น",
    "ใจร้อน",
    "อารมณ์ดี",
    "อารมณ์เสีย",
    "หงุดหงิด",
    "ร้องไห้",
    "หัวเราะ",
    "ยิ้ม",
    "ยิ้มแย้ม",
    "เหงา",
    "เศร้า",
    "คิดถึง",
    "ปลื้ม",
    "พอใจ",
    "ผิดหวัง",
    "สมหวัง",
    "เจ็บใจ",
    "คับแค้น",
    "ทุกข์",
    "ทุกข์ร้อน",
    // abstract nouns
    "ความคิด",
    "ความจริง",
    "ความหมาย",
    "ความสุข",
    "ความทุกข์",
    "ความรัก",
    "ความกลัว",
    "ความหวัง",
    "ความฝัน",
    "เป้าหมาย",
    "จุดประสงค์",
    "วัตถุประสงค์",
    "เหตุผล",
    "หลักการ",
    "กฎเกณฑ์",
    "แนวคิด",
    "มุมมอง",
    "ความเห็น",
    "ความรู้สึก",
    "ประสบการณ์",
    "โอกาส",
    "ปัญหา",
    "ทางออก",
    "ทางแก้",
    "ความเชื่อ",
    "ความคิดสร้างสรรค์",
    "แรงบันดาลใจ",
    "แรงใจ",
    "กำลังใจ",
    "โชค",
    "เคราะห์",
    "บุญ",
    "บาป",
    "กรรม",
    "ชะตา",
    "วาสนา",
    // descriptive adjectives
    "สวย",
    "หล่อ",
    "น่ารัก",
    "เก่ง",
    "ฉลาด",
    "โง่",
    "ขยัน",
    "เกียจคร้าน",
    "ขี้เกียจ",
    "ซื่อสัตย์",
    "จริงใจ",
    "ใจดี",
    "ใจร้าย",
    "ใจกว้าง",
    "ใจแคบ",
    "เงียบ",
    "ดัง",
    "ค่อย",
    "นิ่ง",
    "วุ่นวาย",
    "สงบ",
    "เรียบร้อย",
    "สะอาด",
    "สกปรก",
    "สดใส",
    "มืดมน",
    // question words & connector particles
    "ทำไม",
    "อย่างไร",
    "ยังไง",
    "เมื่อไหร่",
    "เท่าไหร่",
    "กี่",
    "ไหน",
    "ไหม",
    "มั้ย",
    "หรอ",
    "รึ",
    "หรือเปล่า",
    "สิ",
    "หน่อย",
    "เถอะ",
    "ละ",
    "นะคะ",
    "คะ",
    // connectives & prepositions
    "ภายใน",
    "ภายนอก",
    "ระหว่าง",
    "ตาม",
    "ด้วยกัน",
    "จน",
    "จนกระทั่ง",
    "ตั้งแต่",
    "จนกว่า",
    "เว้นแต่",
    "นอกจาก",
    "นอกเหนือ",
    "แม้",
    "แม้แต่",
    "แม้กระทั่ง",
    "ทั้ง",
    "ทั้งหมด",
    "ทั้งสิ้น",
    "ต่าง",
    "เช่น",
    "ประมาณ",
    "เกือบ",
    "ราว",
    "เฉพาะ",
    "เท่านั้น",
    "เอง",
    "หาก",
    "ถึงแม้",
    "ทั้งนี้",
    "ฉะนั้น",
    "ดังนั้น",
    "จึง",
    "ย่อม",
    "คง",
    "น่าจะ",
    "อาจ",
    // places
    "ตลาด",
    "โรงพยาบาล",
    "คลินิก",
    "ร้านยา",
    "ร้านอาหาร",
    "ร้านกาแฟ",
    "ร้านสะดวกซื้อ",
    "ห้างสรรพสินค้า",
    "ซูเปอร์มาร์เก็ต",
    "ไปรษณีย์",
    "ธนาคาร",
    "สถานีตำรวจ",
    "สถานีดับเพลิง",
    "อุทยาน",
    "สวนสาธารณะ",
    "วัด",
    "โบสถ์",
    "มัสยิด",
    "วิหาร",
    "เจดีย์",
    "พระราชวัง",
    "วัง",
    "ปราสาท",
    "คุก",
    "เรือนจำ",
    "สำนักงาน",
    "อาคาร",
    "ตึก",
    "หมู่บ้าน",
    "ชุมชน",
    "ตำบล",
    "อำเภอ",
    "จังหวัด",
    "ภาค",
    "ประเทศ",
    "ต่างประเทศ",
    "ชนบท",
    "ชายแดน",
    "ท่าเรือ",
    "สนามบิน",
    "สถานีรถไฟ",
    "โรงแรม",
    "รีสอร์ต",
    "สวนสนุก",
    "พิพิธภัณฑ์",
    "ห้องสมุด",
    "โรงละคร",
    "โรงภาพยนตร์",
    "สระว่ายน้ำ",
    "ฟิตเนส",
    "มหาวิทยาลัย",
    "วิทยาลัย",
    "โรงเรียน",
    "อนุบาล",
    "ประถม",
    "มัธยม",
    "สนามกีฬา",
    "สนามเด็กเล่น",
    "คาเฟ่",
    "ร้านค้า",
    // house & furniture
    "ประตู",
    "หน้าต่าง",
    "ผนัง",
    "กำแพง",
    "หลังคา",
    "พื้น",
    "เพดาน",
    "บันได",
    "ระเบียง",
    "สนาม",
    "ห้อง",
    "ครัว",
    "ห้องนอน",
    "ห้องน้ำ",
    "ห้องนั่งเล่น",
    "ห้องทำงาน",
    "เฟอร์นิเจอร์",
    "เตียง",
    "หมอน",
    "ผ้าห่ม",
    "ตู้",
    "ตู้เย็น",
    "โต๊ะ",
    "เก้าอี้",
    "โซฟา",
    "กระจก",
    "โคมไฟ",
    "พัดลม",
    "แอร์",
    "เครื่องซักผ้า",
    "เตารีด",
    "ไมโครเวฟ",
    "อ่างล้างหน้า",
    "อ่างอาบน้ำ",
    "ฝักบัว",
    "ชักโครก",
    // school & learning
    "หนังสือ",
    "สมุด",
    "ปากกา",
    "ดินสอ",
    "ยางลบ",
    "ไม้บรรทัด",
    "กระดาษ",
    "ตำรา",
    "แบบฝึกหัด",
    "ข้อสอบ",
    "สอบ",
    "วิชา",
    "เรียน",
    "สอน",
    "จดบันทึก",
    "การบ้าน",
    "ห้องเรียน",
    "ตารางเรียน",
    "บทเรียน",
    "ความรู้",
    "ท่องจำ",
    "ฝึก",
    "ฝึกฝน",
    // health & medicine
    "ยา",
    "ไข้",
    "ป่วย",
    "เจ็บ",
    "บาดเจ็บ",
    "แผล",
    "หวัด",
    "ไอ",
    "จาม",
    "ฉีดยา",
    "ตรวจร่างกาย",
    "ผ่าตัด",
    "สุขภาพ",
    "แข็งแรง",
    "อ่อนแอ",
    "เจ็บปวด",
    "ปวดหัว",
    "ปวดท้อง",
    // clothing & accessories
    "เสื้อ",
    "กางเกง",
    "กระโปรง",
    "ชุด",
    "เดรส",
    "กระเป๋า",
    "รองเท้า",
    "ถุงเท้า",
    "ถุงมือ",
    "หมวก",
    "เข็มขัด",
    "ผ้าพันคอ",
    "แว่นตา",
    "นาฬิกา",
    "สร้อย",
    "แหวน",
    "ต่างหู",
    "กำไล",
    "เสื้อผ้า",
    "เสื้อยืด",
    "เสื้อเชิ้ต",
    "กางเกงยีนส์",
    "ชุดนอน",
    "ชุดว่ายน้ำ",
    "ผ้าไหม",
    "ผ้าฝ้าย",
    "ผ้า",
    // work & business
    "ประชุม",
    "หารือ",
    "ปรึกษา",
    "วางแผน",
    "กำหนดการ",
    "ตารางงาน",
    "งบประมาณ",
    "รายรับ",
    "รายจ่าย",
    "กำไร",
    "ขาดทุน",
    "ทุน",
    "ราคา",
    "ค่าใช้จ่าย",
    "ต้นทุน",
    "ภาษี",
    "ใบเสร็จ",
    "ใบกำกับ",
    "จัดส่ง",
    "ขนส่ง",
    "สต็อก",
    "สินค้า",
    "ต่อรอง",
    "ขายส่ง",
    "ขายปลีก",
    "โปรโมชัน",
    "ส่วนลด",
    "ซัพพลายเออร์",
    // travel & transport
    "ตั๋ว",
    "เครื่องบิน",
    "รถไฟ",
    "รถทัวร์",
    "รถไฟฟ้า",
    "รถเมล์",
    "แท็กซี่",
    "รถยนต์",
    "รถจักรยานยนต์",
    "จักรยาน",
    "เรือ",
    "เรือข้ามฟาก",
    "ล่องเรือ",
    "บิน",
    "เช็คอิน",
    "ที่พัก",
    "นักท่องเที่ยว",
    "แผนที่",
    "กระเป๋าเดินทาง",
    "เดินทาง",
    "จุดหมาย",
    "เส้นทาง",
    "ถนน",
    "ทางหลวง",
    "สะพาน",
    "อุโมงค์",
    "ป้ายรถเมล์",
    "ทางแยก",
    "สี่แยก",
    "ไฟแดง",
    "ไฟเขียว",
    "เข็มขัดนิรภัย",
    "หมวกกันน็อก",
    "ปั๊มน้ำมัน",
    "ขับรถ",
    // verbs of daily life
    "ดื่ม",
    "นอน",
    "ตื่น",
    "อาบน้ำ",
    "แปรงฟัน",
    "ล้างหน้า",
    "แต่งตัว",
    "กลับบ้าน",
    "พักผ่อน",
    "ล้างจาน",
    "กวาดบ้าน",
    "ถูบ้าน",
    "ซักผ้า",
    "รีดผ้า",
    "เก็บของ",
    "จ่ายเงิน",
    "ถอนเงิน",
    "โอนเงิน",
    "ฝากเงิน",
    "กู้ยืม",
    "เดิน",
    "วิ่ง",
    "กระโดด",
    "ว่ายน้ำ",
    "ปั่นจักรยาน",
    "ขี่จักรยาน",
    "เล่นกีฬา",
    "ออกกำลังกาย",
    "ดูทีวี",
    "ฟังเพลง",
    "อ่านหนังสือ",
    "วาดรูป",
    "ระบายสี",
    "ร้องเพลง",
    "เต้นรำ",
    "เล่นดนตรี",
    "เล่นเกม",
    "โทรหา",
    "รับสาย",
    "ส่งข้อความ",
    "ถ่ายรูป",
    "ถ่ายวิดีโอ",
    "โพสต์",
    "แชร์",
    "คุย",
    "แชท",
    "สนทนา",
    "พูด",
    "บอก",
    "เล่า",
    "อธิบาย",
    "ทักทาย",
    "ขอบคุณ",
    "ขอโทษ",
    "ให้อภัย",
    "พบ",
    "เจอ",
    "ไปเที่ยว",
    "ท่องเที่ยว",
    "เที่ยวชม",
    "เลี้ยว",
    "จอด",
    "รอ",
    "คอย",
    "นัดหมาย",
    "เลื่อน",
    "เลิก",
    "ฉลอง",
    "จอง",
    "ซื้อ",
    "ขาย",
    "ชำระ",
    "จ่าย",
    "ชำระเงิน",
    "ประหยัด",
    "ออม",
    "หยุดงาน",
    "ลาป่วย",
    "ลากิจ",
    "ลาพักร้อน",
    "ลงทะเบียน",
    "ต่ออายุ",
    "ทำธุระ",
    "ไปส่ง",
    "ไปรับ",
    "รีบ",
    "เร่ง",
    "ทำให้",
    "ช่วยเหลือ",
    // legal seeds (single lexical words / established legal compounds only)
    "กฎหมาย",
    "รัฐธรรมนูญ",
    "ประมวล",
    "ระเบียบ",
    "ข้อบังคับ",
    "ประกาศ",
    "คำสั่ง",
    "คำพิพากษา",
    "คำร้อง",
    "คำฟ้อง",
    "ฎีกา",
    "อุทธรณ์",
    "ศาล",
    "ตุลาการ",
    "ผู้พิพากษา",
    "โจทก์",
    "จำเลย",
    "ทนายความ",
    "ทนาย",
    "พยาน",
    "ไต่สวน",
    "สืบพยาน",
    "นำสืบ",
    "คำให้การ",
    "ให้การ",
    "กำหนดโทษ",
    "จำคุก",
    "โทษ",
    "ปรับ",
    "รอลงอาญา",
    "ประกันตัว",
    "ปล่อยชั่วคราว",
    "อาชญากรรม",
    "คดี",
    "คดีแพ่ง",
    "คดีอาญา",
    "ละเมิด",
    "ผู้เสียหาย",
    "สิทธิ",
    "เสรีภาพ",
    "ทรัพย์สิน",
    "กรรมสิทธิ์",
    "ครอบครอง",
    "ผู้ถือกรรมสิทธิ์",
    "อายุความ",
    "นิติกรรม",
    "นิติบุคคล",
    "บุคคลธรรมดา",
    "ผู้เยาว์",
    "สภาพบุคคล",
    "ภูมิลำเนา",
    "ทะเบียน",
    "ทะเบียนบ้าน",
    "ทะเบียนราษฎร",
    "บัตรประชาชน",
    "สูติบัตร",
    "ทะเบียนสมรส",
    "ทะเบียนหย่า",
    "หย่า",
    "มรดก",
    "พินัยกรรม",
    "ทายาท",
    "ผู้รับมรดก",
    "ผู้ทำพินัยกรรม",
    "ทรัพย์",
    "สังหาริมทรัพย์",
    "อสังหาริมทรัพย์",
    "สิทธิเรียกร้อง",
    "ใบอนุญาต",
    "ใบขับขี่",
    "ทะเบียนรถ",
    "ป้ายทะเบียน",
    "หนังสือเดินทาง",
    "วีซ่า",
    "สัญญา",
    "สัญญาเช่า",
    "สัญญาจ้าง",
    "รับจ้าง",
    "จ้างทำของ",
    "เช่า",
    "เช่าซื้อ",
    "ซื้อขาย",
    "ขายฝาก",
    "จำนอง",
    "จำนำ",
    "ค้ำประกัน",
    "ผู้ค้ำประกัน",
    "หลักประกัน",
    "ประกันภัย",
    "ประกันชีวิต",
    "ประกันสุขภาพ",
    "หนี้",
    "หนี้สิน",
    "ลูกหนี้",
    "เจ้าหนี้",
    "ใช้หนี้",
    "ชำระหนี้",
    "ค้างชำระ",
    "ผิดนัด",
    "ดอกเบี้ย",
    "เงินต้น",
    "ต้นเงิน",
    "ล้มละลาย",
    "พิทักษ์ทรัพย์",
    "ฟื้นฟูกิจการ",
    "ฟ้อง",
    "ฟ้องแย้ง",
    "ฟ้องร้อง",
    "ผู้ร้อง",
    "ผู้คัดค้าน",
    "ลงโทษ",
    "บทลงโทษ",
    "ตักเตือน",
    "มาตรการ",
    "อายัด",
    "ยึดทรัพย์",
    "ขายทอดตลาด",
    "บังคับคดี",
    "หมายศาล",
    "หมายเรียก",
    "สอบสวน",
    "สืบสวน",
    "จับกุม",
    "ควบคุมตัว",
    "ฝากขัง",
    "พิสูจน์",
    "ศาลชั้นต้น",
    "ศาลอุทธรณ์",
    "ศาลฎีกา",
    "หน่วยงาน",
    "ราชการ",
    "รัฐมนตรี",
    "กระทรวง",
    "กรม",
    "ข้าราชการ",
    "พนักงานราชการ",
    "คณะรัฐมนตรี",
    "รัฐสภา",
    "สภานิติบัญญัติ",
    "ผู้ตรวจการแผ่นดิน",
    "เทศบาล",
    "อัยการ",
    "อัยการสูงสุด",
    "พนักงานอัยการ",
    "เจ้าพนักงาน",
    "พนักงานสอบสวน",
    // literary seeds
    "อักษร",
    "อักขรวิธี",
    "ร้อยแก้ว",
    "ร้อยกรอง",
    "ฉันท์",
    "กาพย์",
    "กลอน",
    "กลอนแปด",
    "กลอนสุภาพ",
    "นิราศ",
    "นิทาน",
    "นิทานพื้นบ้าน",
    "พงศาวดาร",
    "จารึก",
    "ตำนาน",
    "ตัวละคร",
    "สำนวน",
    "โวหาร",
    "อุปมา",
    "อุปมาอุปไมย",
    "นามนัย",
    "รจนา",
    "รังสรรค์",
    "สรรค์",
    "ประพันธ์",
    "ผู้ประพันธ์",
    "บทประพันธ์",
    "คำประพันธ์",
    "กวี",
    "กวีนิพนธ์",
    "ฉันทลักษณ์",
    "สัมผัส",
    "วาทศิลป์",
    "วาทะ",
    "คำคม",
    "สุภาษิต",
    "คำพังเพย",
    "คติ",
    "เรื่องสั้น",
    "นวนิยาย",
    "บทละคร",
    "ละคร",
    "ชีวประวัติ",
    "อัตชีวประวัติ",
    "จดหมายเหตุ",
    "วรรณคดี",
    "วรรณกรรม",
    "บทกวี",
    "บทเพลง",
    "เพลง",
    "เพลงกล่อมเด็ก",
    "บทร้อง",
    "รำพึง",
    "ครวญ",
    "คร่ำครวญ",
    "พรรณนา",
    "บรรยาย",
    "เปรียบเทียบ",
    "ปรัมปรา",
    "พิจารณา",
    "พินิจ",
    "ไตร่ตรอง",
];

/// Longest dictionary entry length, in characters.
const DICT_MAX_CHARS: usize = max_word_chars(THAI_DEFAULT_WORDS);

const fn max_word_chars(words: &[&str]) -> usize {
    let mut max = 0;
    let mut i = 0;
    while i < words.len() {
        // Count characters as bytes that are not UTF-8 continuation bytes,
        // which is all a const fn can do without iterator adapters.
        let bytes = words[i].as_bytes();
        let mut len = 0;
        let mut j = 0;
        while j < bytes.len() {
            if bytes[j] & 0xC0 != 0x80 {
                len += 1;
            }
            j += 1;
        }
        if len > max {
            max = len;
        }
        i += 1;
    }
    max
}

/// Dictionary lookup set, built once from [`THAI_DEFAULT_WORDS`].
fn dictionary() -> &'static HashSet<&'static str> {
    static DICT: OnceLock<HashSet<&'static str>> = OnceLock::new();
    DICT.get_or_init(|| THAI_DEFAULT_WORDS.iter().copied().collect())
}

/// True for characters in the Thai block, U+0E00..U+0E7F.
fn is_thai_char(c: char) -> bool {
    matches!(c, '\u{0E00}'..='\u{0E7F}')
}

/// True for Thai tone-level marks U+0E48..U+0E4D (the four tone marks,
/// thanthakhat and nikhahit). Vowel signs are deliberately not included.
fn is_tone_mark(c: char) -> bool {
    matches!(c, '\u{0E48}'..='\u{0E4D}')
}

/// True for Thai consonants, U+0E01..U+0E2E (ก .. ฮ).
fn is_thai_consonant(c: char) -> bool {
    matches!(c, '\u{0E01}'..='\u{0E2E}')
}

/// Normalize text before lexical processing by stripping zero-width/format
/// characters (U+200B, U+200C, U+200D, U+FEFF) that would otherwise split a
/// Thai word or a Latin token. No Unicode NFC composition is performed; see
/// the module-level limitation note. Pure-Latin text without zero-width
/// characters passes through unchanged, and the transform is idempotent.
pub fn normalize_thai_input(text: &str) -> String {
    text.chars()
        .filter(|c| !matches!(c, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}'))
        .collect()
}

/// True when `text` contains any character from the Thai block
/// (U+0E00..U+0E7F).
pub fn has_thai(text: &str) -> bool {
    text.chars().any(is_thai_char)
}

/// Tone-tolerant form of `text`: removes only the tone-level marks
/// U+0E48..U+0E4D (keeping every vowel intact) and lowercases the result.
/// For example `loose_form("ติดตั้ง") == "ติดตัง"`. This form is only used for
/// relaxed fallback lookups, never as the indexed content itself.
pub fn loose_form(text: &str) -> String {
    normalize_thai_input(text)
        .to_lowercase()
        .chars()
        .filter(|c| !is_tone_mark(*c))
        .collect()
}

/// Split a non-Thai segment into lowercase word tokens on runs of
/// non-alphanumeric characters.
fn push_latin_tokens(segment: &str, out: &mut Vec<String>) {
    if segment.is_empty() {
        return;
    }
    for token in segment.to_lowercase().split(|c: char| !c.is_alphanumeric()) {
        if !token.is_empty() {
            out.push(token.to_string());
        }
    }
}

/// Segment one Thai run with the dictionary (longest match first), falling
/// back to a syllable heuristic: the leading character plus every following
/// non-consonant (vowels/marks) up to the next consonant. The result is a
/// partition of `run` — tokens always rejoin to the input and the scan always
/// advances.
fn dict_segment(run: &str) -> Vec<String> {
    let chars: Vec<char> = run.chars().collect();
    let mut offsets: Vec<usize> = run.char_indices().map(|(index, _)| index).collect();
    offsets.push(run.len());
    let dict = dictionary();

    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let max_len = DICT_MAX_CHARS.min(chars.len() - i);
        let mut matched_len: Option<usize> = None;
        for len in (1..=max_len).rev() {
            let candidate = &run[offsets[i]..offsets[i + len]];
            if dict.contains(candidate) {
                matched_len = Some(len);
                break;
            }
        }
        if let Some(len) = matched_len {
            out.push(run[offsets[i]..offsets[i + len]].to_string());
            i += len;
            continue;
        }
        let mut end = i + 1;
        while end < chars.len() && !is_thai_consonant(chars[end]) {
            end += 1;
        }
        out.push(run[offsets[i]..offsets[end]].to_string());
        i = end;
    }
    out
}

/// Tokenize mixed Thai/English text into lowercase word tokens.
///
/// Thai runs go through dictionary segmentation (see [`dict_segment`]); every
/// other segment is split on non-alphanumeric characters and lowercased.
/// Thai tokens partition their run, so tokens of a purely Thai input rejoin
/// to the (zero-width-normalized) input exactly.
pub fn word_tokens(text: &str) -> Vec<String> {
    let input = normalize_thai_input(text);
    let mut out: Vec<String> = Vec::new();
    let mut segment_start = 0_usize;
    let mut in_thai = false;

    for (index, ch) in input
        .char_indices()
        .chain(std::iter::once((input.len(), '\0')))
    {
        if is_thai_char(ch) && !in_thai {
            push_latin_tokens(&input[segment_start..index], &mut out);
            segment_start = index;
            in_thai = true;
        } else if !is_thai_char(ch) && in_thai {
            for token in dict_segment(&input[segment_start..index]) {
                out.push(token.to_lowercase());
            }
            segment_start = index;
            in_thai = false;
        }
    }
    if !in_thai && segment_start < input.len() {
        push_latin_tokens(&input[segment_start..], &mut out);
    }
    out
}

/// Collapse every run of plain spaces to a single space (tabs and other
/// whitespace are left untouched).
fn collapse_spaces(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut previous_was_space = false;
    for ch in text.chars() {
        if ch == ' ' {
            if !previous_was_space {
                out.push(ch);
            }
            previous_was_space = true;
        } else {
            out.push(ch);
            previous_was_space = false;
        }
    }
    out
}

/// Text to store in the FTS index: Thai runs get spaces between words (with
/// a space before and after each run) and repeated spaces are collapsed,
/// while everything else is left untouched. For example a Thai run becomes
/// `" word1 word2 "` surrounded by single spaces.
///
/// The transform is idempotent — applying it twice yields the same string —
/// and text without Thai is returned unchanged (after zero-width stripping).
pub fn segment_for_index(text: &str) -> String {
    let input = normalize_thai_input(text);
    if !has_thai(&input) {
        return input;
    }

    let mut out = String::with_capacity(input.len() + 2);
    let mut last = 0_usize;
    let mut run_start: Option<usize> = None;

    for (index, ch) in input
        .char_indices()
        .chain(std::iter::once((input.len(), '\0')))
    {
        if is_thai_char(ch) && run_start.is_none() {
            out.push_str(&input[last..index]);
            run_start = Some(index);
        } else if !is_thai_char(ch) {
            if let Some(start) = run_start.take() {
                let tokens = dict_segment(&input[start..index]);
                out.push(' ');
                out.push_str(&tokens.join(" "));
                out.push(' ');
                last = index;
            }
        }
    }

    collapse_spaces(&out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_has_thai_detects_thai_block() {
        assert!(has_thai("ติดตั้งโปรแกรม"));
        assert!(has_thai("hello โลก world"));
        assert!(!has_thai("hello world"));
        assert!(!has_thai(""));
        assert!(!has_thai("12345 !@#"));
    }

    #[test]
    fn test_loose_form_strips_tone_marks_keeps_vowels() {
        assert_eq!(loose_form("ติดตั้ง"), "ติดตัง");
        assert_eq!(loose_form("ค้นหา"), "คนหา");
        assert_eq!(loose_form("ข้อมูล"), "ขอมูล");
        assert_eq!(loose_form("HELLO"), "hello");
        assert_eq!(loose_form("hello world"), "hello world");
        // Loose form is a fixed point.
        assert_eq!(
            loose_form(&loose_form("ติดตั้งโปรแกรม")),
            loose_form("ติดตั้งโปรแกรม")
        );
    }

    #[test]
    fn test_normalize_strips_zero_width() {
        assert_eq!(normalize_thai_input("ติด\u{200B}ตั้ง"), "ติดตั้ง");
        assert_eq!(
            normalize_thai_input("\u{FEFF}hello\u{200C}world\u{200D}"),
            "helloworld"
        );
        assert_eq!(normalize_thai_input("plain text"), "plain text");
        // Removal happens before run detection, so a zero-width char inside a
        // Thai word does not split the run.
        assert_eq!(segment_for_index("ติด\u{200B}ตั้ง"), " ติดตั้ง ");
    }

    #[test]
    fn test_word_tokens_thai_rejoins_to_input() {
        let tokens = word_tokens("ติดตั้งโปรแกรม");
        assert!(tokens.len() >= 2, "tokens: {tokens:?}");
        assert_eq!(tokens.concat(), "ติดตั้งโปรแกรม");
        assert_eq!(tokens, vec!["ติดตั้ง".to_string(), "โปรแกรม".to_string()]);
    }

    #[test]
    fn test_word_tokens_mixed_thai_english() {
        let tokens = word_tokens("ใช้pnpm");
        assert_eq!(tokens, vec!["ใช้".to_string(), "pnpm".to_string()]);

        let tokens = word_tokens("ติดตั้ง rust โปรแกรม");
        assert_eq!(
            tokens,
            vec![
                "ติดตั้ง".to_string(),
                "rust".to_string(),
                "โปรแกรม".to_string()
            ]
        );
    }

    #[test]
    fn test_word_tokens_english_splits_on_non_alphanumeric() {
        assert_eq!(
            word_tokens("Hello, Rust world!"),
            vec!["hello".to_string(), "rust".to_string(), "world".to_string()]
        );
        assert!(word_tokens("").is_empty());
        assert!(word_tokens("!!! ---").is_empty());
    }

    #[test]
    fn test_word_tokens_unknown_thai_never_drops_characters() {
        for input in ["กขคงจฉ", "ต๊อบแก๊บ", "ระบบค้นหาข้อมูลภาษาไทย"]
        {
            let tokens = word_tokens(input);
            assert_eq!(tokens.concat(), input, "input: {input}");
        }
    }

    #[test]
    fn test_segment_for_index_wraps_thai_runs_in_spaces() {
        let segmented = segment_for_index("ติดตั้ง");
        assert!(segmented.starts_with(' '), "segmented: {segmented:?}");
        assert!(segmented.ends_with(' '), "segmented: {segmented:?}");
        assert_eq!(segmented.trim(), "ติดตั้ง");
        assert_eq!(segmented, " ติดตั้ง ");

        let segmented = segment_for_index("ติดตั้งโปรแกรม");
        assert_eq!(segmented, " ติดตั้ง โปรแกรม ");
    }

    #[test]
    fn test_segment_for_index_is_idempotent() {
        for input in [
            "ติดตั้ง",
            "ติดตั้งโปรแกรม",
            "ติดตั้ง rust โปรแกรมภาษาไทย",
            "ระบบค้นหาข้อมูล",
        ] {
            let once = segment_for_index(input);
            let twice = segment_for_index(&once);
            assert_eq!(once, twice, "input: {input}");
        }
    }

    #[test]
    fn test_segment_for_index_without_thai_is_unchanged() {
        assert_eq!(segment_for_index("hello world"), "hello world");
        assert_eq!(
            segment_for_index("rust  programming   language"),
            "rust  programming   language"
        );
        assert_eq!(segment_for_index(""), "");
    }

    #[test]
    fn test_dictionary_contains_expected_seed_words() {
        for word in ["ติดตั้ง", "โปรแกรม", "กฎหมาย", "วรรณคดี", "ฐานข้อมูล"]
        {
            assert!(THAI_DEFAULT_WORDS.contains(&word), "missing word: {word}");
        }
        assert!(
            THAI_DEFAULT_WORDS.len() > 1000,
            "dictionary unexpectedly small: {}",
            THAI_DEFAULT_WORDS.len()
        );
    }
}
