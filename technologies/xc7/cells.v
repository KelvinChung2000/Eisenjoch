/*
 *  yosys -- Yosys Open SYnthesis Suite
 *
 *  Copyright (C) 2012  Claire Xenia Wolf <claire@yosyshq.com>
 *
 *  Permission to use, copy, modify, and/or distribute this software for any
 *  purpose with or without fee is hereby granted, provided that the above
 *  copyright notice and this permission notice appear in all copies.
 *
 *  THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 *  WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 *  MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 *  ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 *  WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 *  ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 *  OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 *
 */


// Black boxes with the ports, parameters and attributes of cells_sim.v, for the
// cells that the map files use.

(* blackbox, area = 1, cover_delay = 124 *) module LUT1 #(parameter [1:0] INIT = 0) (output O, input I0); endmodule
(* blackbox, area = 1, cover_delay = 124 *) module LUT2 #(parameter [3:0] INIT = 0) (output O, input I0, I1); endmodule
(* blackbox, area = 1, cover_delay = 124 *) module LUT3 #(parameter [7:0] INIT = 0) (output O, input I0, I1, I2); endmodule
(* blackbox, area = 1, cover_delay = 124 *) module LUT4 #(parameter [15:0] INIT = 0) (output O, input I0, I1, I2, I3); endmodule
(* blackbox, area = 1, cover_delay = 124 *) module LUT5 #(parameter [31:0] INIT = 0) (output O, input I0, I1, I2, I3, I4); endmodule
(* blackbox, area = 1, cover_delay = 124, bel = "SLICE_LUTX", bels = 2, net_delay = 300, cover_net_delay = 950 *) module LUT6 #(parameter [63:0] INIT = 0) (output O, input I0, I1, I2, I3, I4, I5); endmodule
(* blackbox *) module INV (output O, input I); endmodule
(* blackbox *) module MUXF7 (output O, (* dedicated *) input I0, (* dedicated *) input I1, input S); endmodule
(* blackbox *) module MUXF8 (output O, (* dedicated *) input I0, (* dedicated *) input I1, input S); endmodule
(* blackbox *) module MUXF9 (output O, input I0, I1, S); endmodule
(* blackbox, bel = "CARRY4" *) module CARRY4 ((* chain_out = "CO3" *) output [3:0] CO, output [3:0] O, (* chain_in = "CIN", dedicated *) input CI, input CYINIT, input [3:0] DI, (* lut_inputs = 4 *) input [3:0] S); endmodule

(* blackbox, area = 0.5 *) module FDRE #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, D, R); endmodule
(* blackbox, area = 0.5 *) module FDRE_1 #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, D, R); endmodule
(* blackbox, area = 0.5 *) module FDSE #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, S); endmodule
(* blackbox, area = 0.5 *) module FDSE_1 #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, S); endmodule
(* blackbox, area = 0.5 *) module FDCE #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, CLR, D); endmodule
(* blackbox, area = 0.5 *) module FDCE_1 #(parameter [0:0] INIT = 0) (output Q, (* clkbuf_sink *) input C, input CE, CLR, D); endmodule
(* blackbox, area = 0.5 *) module FDPE #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, PRE); endmodule
(* blackbox, area = 0.5 *) module FDPE_1 #(parameter [0:0] INIT = 1) (output Q, (* clkbuf_sink *) input C, input CE, D, PRE); endmodule
(* blackbox, area = 0.5 *) module LDCE #(parameter [0:0] INIT = 0, IS_G_INVERTED = 0) (output Q, input CLR, D, G, GE); endmodule
(* blackbox, area = 0.5 *) module LDPE #(parameter [0:0] INIT = 1, IS_G_INVERTED = 0) (output Q, input D, G, GE, PRE); endmodule

(* blackbox *) module IBUF (output O, (* iopad_external_pin *) input I); endmodule
(* blackbox *) module OBUF ((* iopad_external_pin *) output O, input I); endmodule
(* blackbox *) module BUFG ((* clkbuf_driver *) output O, input I); endmodule

(* blackbox, area = 4, lut_pin = "WE" *) module RAM32M #(parameter [63:0] INIT_A = 0, INIT_B = 0, INIT_C = 0, INIT_D = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output [1:0] DOA, DOB, DOC, DOD, input [4:0] ADDRA, ADDRB, ADDRC, ADDRD, input [1:0] DIA, DIB, DIC, DID, (* clkbuf_sink *) input WCLK, input WE); endmodule
(* blackbox, area = 4, lut_pin = "WE" *) module RAM64M #(parameter [63:0] INIT_A = 0, INIT_B = 0, INIT_C = 0, INIT_D = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DOA, DOB, DOC, DOD, input [5:0] ADDRA, ADDRB, ADDRC, ADDRD, input DIA, DIB, DIC, DID, (* clkbuf_sink *) input WCLK, input WE); endmodule
(* blackbox, area = 1, lut_pin = "WE" *) module RAM64X1S #(parameter [63:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input A0, A1, A2, A3, A4, A5, D, (* clkbuf_sink *) input WCLK, input WE); endmodule
(* blackbox, area = 2, lut_pin = "WE" *) module RAM64X1D #(parameter [63:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DPO, SPO, input D, (* clkbuf_sink *) input WCLK, input WE, A0, A1, A2, A3, A4, A5, DPRA0, DPRA1, DPRA2, DPRA3, DPRA4, DPRA5); endmodule
(* blackbox, area = 2, lut_pin = "WE" *) module RAM128X1S #(parameter [127:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input A0, A1, A2, A3, A4, A5, A6, D, (* clkbuf_sink *) input WCLK, input WE); endmodule
(* blackbox, area = 4, lut_pin = "WE" *) module RAM128X1D #(parameter [127:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output DPO, SPO, input D, (* clkbuf_sink *) input WCLK, input WE, input [6:0] A, DPRA); endmodule
(* blackbox, area = 4, lut_pin = "WE" *) module RAM256X1S #(parameter [255:0] INIT = 0, parameter [0:0] IS_WCLK_INVERTED = 0) (output O, input [7:0] A, input D, (* clkbuf_sink *) input WCLK, input WE); endmodule
(* blackbox, area = 1, lut_pin = "WE" *) module SRL16E #(parameter [15:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output Q, input A0, A1, A2, A3, CE, (* clkbuf_sink *) input CLK, input D); endmodule
(* blackbox, area = 1, lut_pin = "WE" *) module SRLC32E #(parameter [31:0] INIT = 0, parameter [0:0] IS_CLK_INVERTED = 0) (output Q, Q31, input [4:0] A, input CE, (* clkbuf_sink *) input CLK, input D); endmodule
(* blackbox, bel = "DSP48E1_DSP48E1" *) module DSP48E1 #(parameter integer ACASCREG=1, ADREG=1, ALUMODEREG=1, AREG=1, parameter
  AUTORESET_PATDET="NO_RESET", A_INPUT="DIRECT", parameter integer BCASCREG=1, BREG=1, parameter B_INPUT="DIRECT", parameter
  integer CARRYINREG=1, CARRYINSELREG=1, CREG=1, DREG=1, INMODEREG=1, MREG=1, OPMODEREG=1, PREG=1, parameter SEL_MASK="MASK",
  SEL_PATTERN="PATTERN", USE_DPORT="FALSE", USE_MULT="MULTIPLY", USE_PATTERN_DETECT="NO_PATDET", USE_SIMD="ONE48", parameter
  [47:0] MASK=48'h3FFFFFFFFFFF, PATTERN=48'h000000000000, parameter [3:0] IS_ALUMODE_INVERTED=0, parameter [0:0]
  IS_CARRYIN_INVERTED=0, IS_CLK_INVERTED=0, parameter [4:0] IS_INMODE_INVERTED=0, parameter [6:0] IS_OPMODE_INVERTED=0) (output
  [29:0] ACOUT, output [17:0] BCOUT, output CARRYCASCOUT, output [3:0] CARRYOUT, output MULTSIGNOUT, OVERFLOW, output [47:0] P,
  output PATTERNBDETECT, PATTERNDETECT, (* chain_out = "PCOUT0" *) output [47:0] PCOUT, output UNDERFLOW, input [29:0] A, ACIN, input [3:0] ALUMODE, input
  [17:0] B, BCIN, input [47:0] C, input CARRYCASCIN, CARRYIN, input [2:0] CARRYINSEL, input CEA1, CEA2, CEAD, CEALUMODE, CEB1,
  CEB2, CEC, CECARRYIN, CECTRL, CED, CEINMODE, CEM, CEP, (* clkbuf_sink *) input CLK, input [24:0] D, input [4:0] INMODE, input
  MULTSIGNIN, input [6:0] OPMODE, (* chain_in = "PCIN0", dedicated *) input [47:0] PCIN, input RSTA, RSTALLCARRYIN, RSTALUMODE, RSTB, RSTC, RSTCTRL, RSTD, RSTINMODE,
  RSTM, RSTP); endmodule
(* blackbox, bel = "RAMB18E1_RAMB18E1" *) module RAMB18E1 #(parameter integer DOA_REG=0, DOB_REG=0, READ_WIDTH_A=0, READ_WIDTH_B=0, WRITE_WIDTH_A=0,
  WRITE_WIDTH_B=0, parameter [255:0] INITP_00=0, INITP_01=0, INITP_02=0, INITP_03=0, INITP_04=0, INITP_05=0, INITP_06=0,
  INITP_07=0, INIT_00=0, INIT_01=0, INIT_02=0, INIT_03=0, INIT_04=0, INIT_05=0, INIT_06=0, INIT_07=0, INIT_08=0, INIT_09=0,
  INIT_0A=0, INIT_0B=0, INIT_0C=0, INIT_0D=0, INIT_0E=0, INIT_0F=0, INIT_10=0, INIT_11=0, INIT_12=0, INIT_13=0, INIT_14=0,
  INIT_15=0, INIT_16=0, INIT_17=0, INIT_18=0, INIT_19=0, INIT_1A=0, INIT_1B=0, INIT_1C=0, INIT_1D=0, INIT_1E=0, INIT_1F=0,
  INIT_20=0, INIT_21=0, INIT_22=0, INIT_23=0, INIT_24=0, INIT_25=0, INIT_26=0, INIT_27=0, INIT_28=0, INIT_29=0, INIT_2A=0,
  INIT_2B=0, INIT_2C=0, INIT_2D=0, INIT_2E=0, INIT_2F=0, INIT_30=0, INIT_31=0, INIT_32=0, INIT_33=0, INIT_34=0, INIT_35=0,
  INIT_36=0, INIT_37=0, INIT_38=0, INIT_39=0, INIT_3A=0, INIT_3B=0, INIT_3C=0, INIT_3D=0, INIT_3E=0, INIT_3F=0, parameter [17:0]
  INIT_A=0, INIT_B=0, SRVAL_A=0, SRVAL_B=0, parameter INIT_FILE="NONE", RAM_MODE="TDP", RDADDR_COLLISION_HWCONFIG="DELAYED_WRITE",
  RSTREG_PRIORITY_A="RSTREG", RSTREG_PRIORITY_B="RSTREG", SIM_COLLISION_CHECK="ALL", SIM_DEVICE="VIRTEX6",
  WRITE_MODE_A="WRITE_FIRST", WRITE_MODE_B="WRITE_FIRST", parameter [0:0] IS_CLKARDCLK_INVERTED=0, IS_CLKBWRCLK_INVERTED=0,
  IS_ENARDEN_INVERTED=0, IS_ENBWREN_INVERTED=0, IS_RSTRAMARSTRAM_INVERTED=0, IS_RSTRAMB_INVERTED=0, IS_RSTREGARSTREG_INVERTED=0,
  IS_RSTREGB_INVERTED=0) ((* clkbuf_sink *) input CLKARDCLK, (* clkbuf_sink *) input CLKBWRCLK, input ENARDEN, ENBWREN,
  REGCEAREGCE, REGCEB, RSTRAMARSTRAM, RSTRAMB, RSTREGARSTREG, RSTREGB, input [13:0] ADDRARDADDR, ADDRBWRADDR, input [15:0] DIADI,
  DIBDI, input [1:0] DIPADIP, DIPBDIP, WEA, input [3:0] WEBWE, output [15:0] DOADO, DOBDO, output [1:0] DOPADOP, DOPBDOP);
  endmodule
(* blackbox, bel = "RAMB18E1_RAMB18E1", bels = 2 *) module RAMB36E1 #(parameter integer DOA_REG=0, DOB_REG=0, READ_WIDTH_A=0, READ_WIDTH_B=0, WRITE_WIDTH_A=0,
  WRITE_WIDTH_B=0, parameter EN_ECC_READ="FALSE", EN_ECC_WRITE="FALSE", INIT_FILE="NONE", RAM_EXTENSION_A="NONE",
  RAM_EXTENSION_B="NONE", RAM_MODE="TDP", RDADDR_COLLISION_HWCONFIG="DELAYED_WRITE", RSTREG_PRIORITY_A="RSTREG",
  RSTREG_PRIORITY_B="RSTREG", SIM_COLLISION_CHECK="ALL", SIM_DEVICE="VIRTEX6", WRITE_MODE_A="WRITE_FIRST",
  WRITE_MODE_B="WRITE_FIRST", parameter [255:0] INITP_00=0, INITP_01=0, INITP_02=0, INITP_03=0, INITP_04=0, INITP_05=0,
  INITP_06=0, INITP_07=0, INITP_08=0, INITP_09=0, INITP_0A=0, INITP_0B=0, INITP_0C=0, INITP_0D=0, INITP_0E=0, INITP_0F=0,
  INIT_00=0, INIT_01=0, INIT_02=0, INIT_03=0, INIT_04=0, INIT_05=0, INIT_06=0, INIT_07=0, INIT_08=0, INIT_09=0, INIT_0A=0,
  INIT_0B=0, INIT_0C=0, INIT_0D=0, INIT_0E=0, INIT_0F=0, INIT_10=0, INIT_11=0, INIT_12=0, INIT_13=0, INIT_14=0, INIT_15=0,
  INIT_16=0, INIT_17=0, INIT_18=0, INIT_19=0, INIT_1A=0, INIT_1B=0, INIT_1C=0, INIT_1D=0, INIT_1E=0, INIT_1F=0, INIT_20=0,
  INIT_21=0, INIT_22=0, INIT_23=0, INIT_24=0, INIT_25=0, INIT_26=0, INIT_27=0, INIT_28=0, INIT_29=0, INIT_2A=0, INIT_2B=0,
  INIT_2C=0, INIT_2D=0, INIT_2E=0, INIT_2F=0, INIT_30=0, INIT_31=0, INIT_32=0, INIT_33=0, INIT_34=0, INIT_35=0, INIT_36=0,
  INIT_37=0, INIT_38=0, INIT_39=0, INIT_3A=0, INIT_3B=0, INIT_3C=0, INIT_3D=0, INIT_3E=0, INIT_3F=0, INIT_40=0, INIT_41=0,
  INIT_42=0, INIT_43=0, INIT_44=0, INIT_45=0, INIT_46=0, INIT_47=0, INIT_48=0, INIT_49=0, INIT_4A=0, INIT_4B=0, INIT_4C=0,
  INIT_4D=0, INIT_4E=0, INIT_4F=0, INIT_50=0, INIT_51=0, INIT_52=0, INIT_53=0, INIT_54=0, INIT_55=0, INIT_56=0, INIT_57=0,
  INIT_58=0, INIT_59=0, INIT_5A=0, INIT_5B=0, INIT_5C=0, INIT_5D=0, INIT_5E=0, INIT_5F=0, INIT_60=0, INIT_61=0, INIT_62=0,
  INIT_63=0, INIT_64=0, INIT_65=0, INIT_66=0, INIT_67=0, INIT_68=0, INIT_69=0, INIT_6A=0, INIT_6B=0, INIT_6C=0, INIT_6D=0,
  INIT_6E=0, INIT_6F=0, INIT_70=0, INIT_71=0, INIT_72=0, INIT_73=0, INIT_74=0, INIT_75=0, INIT_76=0, INIT_77=0, INIT_78=0,
  INIT_79=0, INIT_7A=0, INIT_7B=0, INIT_7C=0, INIT_7D=0, INIT_7E=0, INIT_7F=0, parameter [35:0] INIT_A=0, INIT_B=0, SRVAL_A=0,
  SRVAL_B=0, parameter [0:0] IS_CLKARDCLK_INVERTED=0, IS_CLKBWRCLK_INVERTED=0, IS_ENARDEN_INVERTED=0, IS_ENBWREN_INVERTED=0,
  IS_RSTRAMARSTRAM_INVERTED=0, IS_RSTRAMB_INVERTED=0, IS_RSTREGARSTREG_INVERTED=0, IS_RSTREGB_INVERTED=0) (output CASCADEOUTA,
  CASCADEOUTB, output [31:0] DOADO, DOBDO, output [3:0] DOPADOP, DOPBDOP, output [7:0] ECCPARITY, output [8:0] RDADDRECC, output
  SBITERR, DBITERR, input ENARDEN, (* clkbuf_sink *) input CLKARDCLK, input RSTRAMARSTRAM, RSTREGARSTREG, CASCADEINA, REGCEAREGCE,
  ENBWREN, (* clkbuf_sink *) input CLKBWRCLK, input RSTRAMB, RSTREGB, CASCADEINB, REGCEB, INJECTDBITERR, INJECTSBITERR, input
  [15:0] ADDRARDADDR, ADDRBWRADDR, input [31:0] DIADI, DIBDI, input [3:0] DIPADIP, DIPBDIP, WEA, input [7:0] WEBWE); endmodule
